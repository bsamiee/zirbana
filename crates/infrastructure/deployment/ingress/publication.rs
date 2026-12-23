use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use validated::Validated;
use zirbana::errors::grouped;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Docker, Project};
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_state::environment::{Claim, Snapshot};
use zirbana_state::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget, Revision};

use super::gateway::{Gateway, observed, retained_proxy};
use super::{observation_deadline, observe_until, refused};
use crate::DeploymentError;
use crate::record::Deployed;

// --- [VALUES] --------------------------------------------------------------------------

const DRAIN: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(super) struct Publication {
    pub proxy: String,
    pub previous: Vec<u8>,
    pub retired: BTreeSet<SocketAddr>,
    pub release: Release,
}

#[derive(Deserialize, Serialize, PartialEq)]
pub(super) struct Release {
    pub configuration: Vec<u8>,
    pub backends: BTreeMap<SocketAddr, BackendLocation>,
    pub names: BTreeSet<Domain>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct BackendLocation {
    pub machine: Name,
    pub container: String,
    pub port: NonZero<u16>,
    pub origin: Option<IpAddr>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Unserved,
    Served,
}

impl Release {
    pub(super) fn routes(&self) -> Result<Routes, DeploymentError> { Ok(Routes::read(&self.configuration)?) }
}

impl Publication {
    pub(super) fn recorded(operation: &Operation) -> Result<Option<Self>, DeploymentError> {
        match operation.receipts().first() {
            None => Ok(None),
            Some(NativeReceipt::Route { state }) => Ok(Some(serde_path_to_error::deserialize(state)?)),
            Some(_) => Err(io::Error::new(io::ErrorKind::InvalidData, "the ingress journal has a different operation's receipt").into()),
        }
    }

    pub(super) async fn active(&self, gateway: &Gateway<'_>, routes: &Routes) -> Result<Option<BTreeMap<String, String>>, DeploymentError> {
        match routes.are_loaded(&observed(gateway.docker, &self.proxy).await?) {
            false => Ok(None),
            true if self.release.names.is_empty() => Ok(Some(BTreeMap::new())),
            true => gateway.certificates(&self.proxy, self.release.names.iter()).await,
        }
    }

    pub(super) async fn connected(&self, docker: &Docker) -> Result<BTreeSet<SocketAddr>, DeploymentError> { Ok(&self.retired & &docker.tcp_peers(&self.proxy).await?) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SWITCHING]

impl Gateway<'_> {
    pub(super) async fn switch(
        &self,
        proxy: String,
        release: Release,
        expected: Option<&Routes>,
        (claim, id): (&mut Claim<'_, Deployed>, OperationId),
        (within, bound): (Duration, NonZero<usize>),
        publish: impl AsyncFn(&mut Claim<'_, Deployed>, Stage, Instant) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let deadline = observation_deadline(within)?;
        claim.intend(&id, Timestamp::now(), Some(self.owner.clone())).await?;
        let operation = claim.state().journal().require(&id)?;
        let settled = operation.outcome() == Some(&OperationOutcome::Applied);
        let recorded = Publication::recorded(operation)?;
        let routes = release.routes()?;
        let installed = self.installed(&proxy).await?;
        let publication = match recorded {
            Some(held) => {
                let unchanged = held.proxy == proxy && held.release == release && (installed == release.configuration || !settled && installed == held.previous);
                unchanged.then_some(held).ok_or_else(|| refused(self.owner.name(), "the native proxy changed after this publication was dispatched"))?
            }
            None => {
                let active = observe_until(deadline, async || Ok(Some(observed(self.docker, &proxy).await?))).await?;
                expected.is_none_or(|before| before.are_loaded(&active)).ok_or_else(|| refused(self.owner.name(), "the live ingress configuration drifted from the recorded release"))?;
                let retired = active.upstreams().filter(|upstream| !release.backends.contains_key(upstream)).collect();
                let prepared = Publication { proxy, previous: installed.clone(), retired, release };
                claim.receive(&id, NativeReceipt::Route { state: serde_json::to_value(&prepared)? }).await?;
                prepared
            }
        };
        let converged = async {
            if !settled {
                self.probe(&publication.proxy, &routes, deadline, bound).await?;
            }
            Box::pin(publish(claim, Stage::Unserved, deadline)).await?;
            if installed != publication.release.configuration {
                self.install(&publication.proxy, &publication.release.configuration).await?;
            }
            observe_until(deadline, async || Ok(routes.are_loaded(&observed(self.docker, &publication.proxy).await?).then_some(()))).await?;
            Box::pin(publish(claim, Stage::Served, deadline)).await?;
            observe_until(deadline, async || publication.active(self, &routes).await).await
        }
        .await;
        match converged {
            Ok(certificates) if !settled => finish(claim, &id, certificates).await?,
            Ok(_) => (),
            Err(error) if settled => return Err(error),
            Err(error) => return DeploymentError::cleaned(Err(error), self.restore(&publication, within).await),
        }
        self.drain(&publication, id, claim).await
    }

    async fn probe(&self, proxy: &str, routes: &Routes, deadline: Instant, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let reached = self.docker.reachable_from(proxy, &routes.upstreams().collect(), bound, deadline.saturating_duration_since(Instant::now())).await;
        let failed = reached.into_iter().find_map(|(endpoint, result)| Some((endpoint, result.err()?)));
        failed.map_or(Ok(()), |(endpoint, source)| Err(refused(self.owner.name(), format!("the ingress network cannot reach its backend {endpoint}: {source}"))))
    }

    async fn restore(&self, publication: &Publication, within: Duration) -> Result<(), DeploymentError> {
        self.install(&publication.proxy, &publication.previous).await?;
        let routes = Routes::read(&publication.previous)?;
        observe_until(observation_deadline(within)?, async || Ok(routes.are_loaded(&observed(self.docker, &publication.proxy).await?).then_some(()))).await
    }

    async fn drain(&self, publication: &Publication, published: OperationId, claim: &mut Claim<'_, Deployed>) -> Result<(), DeploymentError> {
        let id = OperationId { action: OperationAction::Drain, ..published };
        if publication.retired.is_empty() || claim.state().journal().get(&id).and_then(Operation::outcome) == Some(&OperationOutcome::Applied) {
            return Ok(());
        }
        claim.intend(&id, Timestamp::now(), Some(self.owner.clone())).await?;
        let within = Routes::read(&publication.previous)?.response_timeout().unwrap_or(DRAIN);
        let drained = observe_until(observation_deadline(within)?, async || Ok(publication.connected(self.docker).await?.is_empty().then(BTreeSet::new))).await;
        let connected = match drained {
            Ok(none) => none,
            Err(_) => publication.connected(self.docker).await?,
        };
        if !connected.is_empty() {
            tracing::warn!(backends = ?connected, "connections still open at the drain deadline close with their backend");
        }
        finish(claim, &id, &connected).await
    }
}

pub(super) async fn finish(claim: &mut Claim<'_, Deployed>, id: &OperationId, evidence: impl Serialize) -> Result<(), DeploymentError> {
    Ok(claim.complete(id, NativeReceipt::Route { state: serde_json::to_value(evidence)? }, Timestamp::now()).await?)
}

pub(crate) async fn detach(project: &Project, docker: &Docker, owner: &Id<{ Kind::Machine }>, claim: &mut Claim<'_, Deployed>, revision: Revision, within: Duration) -> Result<(), DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(()) };
    let release = Release { configuration: Routes::new([])?.render()?, backends: BTreeMap::new(), names: BTreeSet::new() };
    let id = OperationId { revision, target: OperationTarget::Ingress(owner.clone()), action: OperationAction::Publish };
    Gateway::new(docker, project, owner).switch(proxy, release, None, (claim, id), (within, crate::host::processors()?), async |_, _, _| Ok(())).await
}

// --- [HISTORY]

pub(super) fn backend_locations<'release>(machine: &Name, sources: impl Iterator<Item = &'release (SocketAddr, BackendLocation)>) -> Result<BTreeMap<SocketAddr, BackendLocation>, DeploymentError> {
    grouped::<_, _, Vec<_>>(sources.map(|(address, location)| (*address, [location])))
        .into_iter()
        .map(|(address, owners)| {
            let shared = |_| refused(machine, format!("several backend containers share ingress socket {address}"));
            owners.into_iter().all_equal_value().map(|location| (address, location.clone())).map_err(shared)
        })
        .collect::<Validated<_, _>>()
        .ok()
        .map_err(DeploymentError::observations)
}

fn active_publications(state: &Snapshot<Deployed>) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Operation)> {
    let draining = state.journal().unsettled().filter(|(id, _)| id.action == OperationAction::Drain && matches!(id.target, OperationTarget::Ingress(_))).map(|(id, _)| id.revision);
    let active = state.releases().map(|held| held.revision).chain(draining).collect::<BTreeSet<_>>();
    state.journal().iter().filter_map(move |(id, operation)| match &id.target {
        OperationTarget::Ingress(owner) if id.action == OperationAction::Publish && (operation.outcome().is_none() || active.contains(&id.revision)) => Some((owner, operation)),
        _ => None,
    })
}

pub(crate) fn retained_backends(state: &Snapshot<Deployed>) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> {
    let receipts = active_publications(state).filter_map(|(_, operation)| Publication::recorded(operation).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(grouped(receipts.into_iter().flat_map(|held| held.release.backends.into_values().map(|backend| (backend.machine, [backend.container])))))
}

pub(crate) fn occupied(state: &Snapshot<Deployed>, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let held = active_publications(state).filter_map(|(owner, operation)| Publication::recorded(operation).transpose().map(|held| held.map(|held| (owner, held)))).collect::<Result<Vec<_>, _>>()?;
    Ok(held.into_iter().any(|(owner, held)| owner == machine && !held.release.backends.is_empty() || held.release.backends.values().any(|backend| &backend.machine == machine.name())))
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let (routes, sockets) = tokio::join!(observed(docker, &proxy), docker.tcp_peers(&proxy));
    let (routes, sockets) = (routes.map_err(DeploymentError::from), sockets.map_err(DeploymentError::from));
    Validated::from(sockets).map2(Validated::from(routes), |sockets, routes| sockets.into_iter().chain(routes.upstreams()).collect()).ok().map_err(DeploymentError::observations)
}
