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
use zirbana::app::process::Ready;
use zirbana::errors::grouped;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Id, Kind};
use zirbana_docker::containers::is_running;
use zirbana_docker::{Docker, Project};
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_reverse_proxy::traefik::proxy::{Drain, Switch};
use zirbana_state::StateFailure;
use zirbana_state::records::Revision;

use super::gateway::{Gateway, ROUTES, proxy_name, retained_proxy, serving};
use super::{observation_deadline, observe_until, refused};
use crate::DeploymentError;
use crate::inventory::Inventory;
use crate::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(super) struct Publication {
    pub proxy: String,
    pub change: Switch,
    #[serde(default)]
    pub drain_for: Option<Duration>,
    pub release: Release,
}

#[derive(Deserialize, Serialize, PartialEq)]
pub(super) struct Release {
    pub configuration: Routes,
    pub backends: BTreeMap<SocketAddr, BackendLocation>,
    pub names: BTreeSet<Domain>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub domains: BTreeSet<Domain>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct BackendLocation {
    pub machine: Name,
    pub container: String,
    pub port: NonZero<u16>,
    pub origin: Option<IpAddr>,
}

impl Release {
    pub(super) fn dns<'state>(&self, state: &'state Snapshot, revision: Revision) -> impl Iterator<Item = Option<&'state Operation>> {
        self.domains.iter().map(move |domain| state.journal().get(&OperationId { revision, target: OperationTarget::Route(domain.clone()), action: OperationAction::Publish }))
    }
}

impl Publication {
    pub(super) fn recorded(operation: &Operation) -> Result<Option<Self>, DeploymentError> {
        match operation.receipts().first() {
            None => Ok(None),
            Some(NativeReceipt::Route { state }) => Ok(Some(serde_path_to_error::deserialize(state)?)),
            Some(_) => Err(io::Error::new(io::ErrorKind::InvalidData, "the ingress journal has a different operation's receipt").into()),
        }
    }

    pub(super) async fn active(&self, docker: &Docker) -> Result<Option<BTreeMap<String, String>>, DeploymentError> {
        let proxy = serving(docker, &self.proxy);
        match self.release.configuration.are_loaded(&proxy.loaded().await?) {
            false => Ok(None),
            true if self.release.names.is_empty() => Ok(Some(BTreeMap::new())),
            true => Ok(proxy.certificates(&self.release.names.iter().map(ToString::to_string).collect(), Duration::ZERO).await?),
        }
    }

    pub(super) fn drain_remaining(&self, started: Timestamp) -> Duration {
        let within = self.drain_for.unwrap_or_else(|| Ready::within().into());
        let elapsed = Duration::try_from(Timestamp::now().duration_since(started)).unwrap_or_default();
        within.saturating_sub(elapsed)
    }

    pub(super) async fn published(&self, claim: &Claim, id: &OperationId, owner: &Id<{ Kind::Machine }>, certificates: impl Serialize) -> Result<(), DeploymentError> {
        let at = Timestamp::now();
        let receipt = NativeReceipt::Route { state: serde_json::to_value(certificates)? };
        let drain = OperationId { action: OperationAction::Drain, ..id.clone() };
        Ok(claim
            .update(|state| {
                let journal = state.journal_mut();
                journal.complete(id, receipt, at)?;
                if !self.change.retired.is_empty() {
                    journal.intend(&drain, at, Some(owner.clone()))?;
                }
                Ok::<_, StateFailure>(())
            })
            .await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SWITCHING]

impl Gateway<'_> {
    pub(super) async fn resume_drain(&self, claim: &Claim, revision: Revision) -> Result<(), DeploymentError> {
        let target = OperationTarget::Ingress(self.owner.clone());
        let state = claim.state();
        let Some((id, _)) = state.journal().unsettled_for(&target, OperationAction::Drain).filter(|(id, _)| id.revision != revision) else { return Ok(()) };
        let published = OperationId { action: OperationAction::Publish, ..id.clone() };
        let receipt = state.journal().require(&published)?;
        let held = Publication::recorded(receipt)?.ok_or_else(|| refused(self.owner.name(), "the previous ingress drain has no publication receipt"))?;
        if self.docker.container(&held.proxy).await?.is_some_and(|proxy| is_running(&proxy)) {
            let is_current = held.release.configuration.are_loaded(&serving(self.docker, &held.proxy).loaded().await?);
            is_current.ok_or_else(|| refused(self.owner.name(), "the ingress configuration changed before its previous drain finished"))?;
        }
        self.drain(&held, published, claim).await
    }

    pub(super) async fn switch(
        &self,
        proxy: String,
        release: Release,
        expected: Option<&Routes>,
        (claim, id): (&Claim, OperationId),
        (deadline, within, bound): (Instant, Duration, NonZero<usize>),
        publish: impl AsyncFn(&Claim, Instant) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        claim.intend(&id, Timestamp::now(), Some(self.owner.clone())).await?;
        let state = claim.state();
        let operation = state.journal().require(&id)?;
        let settled = operation.outcome() == Some(&OperationOutcome::Applied);
        let recorded = Publication::recorded(operation)?;
        let serving = serving(self.docker, &proxy);
        let installed = serving.installed(ROUTES).await?.unwrap_or_default();
        let publication = match recorded {
            Some(held) if held.proxy == proxy && held.release == release && (installed == release.configuration || !settled && installed == held.change.previous) => held,
            Some(held) if settled || installed != held.change.previous => return Err(refused(self.owner.name(), "the native proxy changed after this publication was dispatched")),
            unsent => {
                let active = observe_until(deadline, async || Ok(Some(serving.loaded().await?))).await?;
                expected.is_none_or(|before| before.are_loaded(&active)).ok_or_else(|| refused(self.owner.name(), "the live ingress configuration drifted from the recorded release"))?;
                let change = serving.prepare(ROUTES, &release.configuration).await?;
                let prepared = Publication { proxy, change, drain_for: Some(within), release };
                if unsent.is_some() {
                    claim.update(|draft| draft.journal_mut().replace(&id, &id, Timestamp::now(), Some(self.owner.clone()))).await?;
                }
                claim.receive(&id, NativeReceipt::Route { state: serde_json::to_value(&prepared)? }).await?;
                prepared
            }
        };
        let routes = &publication.release.configuration;
        let mut served = false;
        let converged = async {
            if !settled {
                self.probe(&publication.proxy, routes, deadline, bound).await?;
            }
            serving.switch(&publication.change, routes, deadline.saturating_duration_since(Instant::now())).await?;
            served = true;
            Box::pin(publish(claim, deadline)).await?;
            observe_until(deadline, async || publication.active(self.docker).await).await
        }
        .await;
        match converged {
            Ok(certificates) if !settled => publication.published(claim, &id, self.owner, certificates).await?,
            Ok(_) => (),
            Err(error) if settled || served && !publication.release.domains.is_empty() || publication.release.dns(&claim.state(), id.revision).flatten().any(|entry| !entry.receipts().is_empty()) =>
                return Err(error),
            Err(error) => return DeploymentError::cleaned(Err(error), serving.restore(&publication.change, routes, within).await),
        }
        self.drain(&publication, id, claim).await
    }

    async fn probe(&self, proxy: &str, routes: &Routes, deadline: Instant, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let reached = self.docker.reachable_from(proxy, &routes.upstreams().collect(), bound, deadline.saturating_duration_since(Instant::now())).await;
        let failed = reached.into_iter().find_map(|(endpoint, result)| Some((endpoint, result.err()?)));
        failed.map_or(Ok(()), |(endpoint, source)| Err(refused(self.owner.name(), format!("the ingress network cannot reach its backend {endpoint}: {source}"))))
    }

    async fn drain(&self, publication: &Publication, published: OperationId, claim: &Claim) -> Result<(), DeploymentError> {
        let id = OperationId { action: OperationAction::Drain, ..published };
        if publication.change.retired.is_empty() || claim.state().journal().get(&id).and_then(Operation::outcome) == Some(&OperationOutcome::Applied) {
            return Ok(());
        }
        claim.intend(&id, Timestamp::now(), Some(self.owner.clone())).await?;
        let within = publication.drain_remaining(claim.state().journal().require(&id)?.at());
        let completion = match serving(self.docker, &publication.proxy).drain(&publication.change, within).await {
            Ok(Drain::Disconnected) => Drain::Disconnected,
            unfinished => {
                tracing::warn!(backends = ?publication.change.retired, error = ?unfinished.err(), "the drain deadline passed and retiring backends can close");
                Drain::Deadline
            }
        };
        finish(claim, &id, completion).await
    }
}

pub(super) async fn finish(claim: &Claim, id: &OperationId, evidence: Drain) -> Result<(), DeploymentError> {
    Ok(claim.complete(id, NativeReceipt::Route { state: serde_json::to_value(evidence)? }, Timestamp::now()).await?)
}

pub(crate) async fn detach(project: &Project, docker: &Docker, owner: &Id<{ Kind::Machine }>, claim: &Claim, revision: Revision, within: Duration) -> Result<(), DeploymentError> {
    let gateway = Gateway::new(docker, project, owner);
    gateway.resume_drain(claim, revision).await?;
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(()) };
    let release = Release { configuration: Routes::default(), backends: BTreeMap::new(), names: BTreeSet::new(), domains: BTreeSet::new() };
    let target = OperationTarget::Ingress(owner.clone());
    let state = claim.state();
    let interrupted =
        state.journal().unsettled_for(&target, OperationAction::Publish).filter(|(_, held)| Publication::recorded(held).is_ok_and(|held| held.is_none_or(|held| held.release == release)));
    let id = interrupted.map_or(OperationId { revision, target, action: OperationAction::Publish }, |(id, _)| id.clone());
    gateway.switch(proxy, release, None, (claim, id), (observation_deadline(within)?, within, crate::host::processors()), async |_, _| Ok(())).await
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
        .map_err(DeploymentError::from)
}

fn active_publications(state: &Snapshot) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Operation)> {
    let journal = state.journal();
    let pending = state.pending().map(|release| release.revision);
    let sources = pending.into_iter().flat_map(|revision| crate::release::lineage(state, revision).skip(1)).collect::<BTreeSet<_>>();
    let publications = journal
        .iter()
        .filter_map(|(id, operation)| match (&id.target, id.action) {
            (OperationTarget::Ingress(owner), OperationAction::Publish) => Some((owner, id, operation)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let applied = publications.iter().copied().filter(|(_, _, operation)| operation.outcome() == Some(&OperationOutcome::Applied));
    let latest = applied.clone().map(|(owner, _, operation)| (owner, operation.sequence())).into_grouping_map().reduce(|held, _, candidate| held.max(candidate));
    let draining = journal
        .unsettled()
        .filter_map(|(id, _)| match (&id.target, id.action) {
            (OperationTarget::Ingress(_), OperationAction::Drain) => {
                let publish = journal.get(&OperationId { action: OperationAction::Publish, ..id.clone() })?;
                applied.clone().filter(|(_, prior, operation)| prior.target == id.target && operation.sequence() < publish.sequence()).map(|(_, _, operation)| operation.sequence()).max()
            }
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    publications.into_iter().filter_map(move |(owner, id, operation)| {
        let latest = latest.get(owner) == Some(&operation.sequence());
        let superseding = sources.contains(&id.revision)
            && pending.is_some_and(|revision| {
                let publish = OperationId { revision, ..id.clone() };
                let drain = OperationId { action: OperationAction::Drain, ..publish.clone() };
                journal.get(&publish).and_then(Operation::outcome) != Some(&OperationOutcome::Applied) || journal.get(&drain).is_some_and(|held| held.outcome().is_none())
            });
        (operation.outcome().is_none() || latest || draining.contains(&operation.sequence()) || superseding).then_some((owner, operation))
    })
}

pub(crate) fn recreated(operation: &Operation, project: &Project, owner: &Name, inventory: &Inventory) -> Result<bool, DeploymentError> {
    let Some(publication) = Publication::recorded(operation)? else { return Ok(false) };
    if publication.release.backends.is_empty() {
        return Ok(false);
    }
    let containers = |name: &Name| inventory.machines.get(name)?.host.as_ref()?.containers();
    let proxy_changed = containers(owner).is_some_and(|containers| containers.get(&proxy_name(project)).map(|held| &held.id) != Some(&publication.proxy));
    let backend_changed = publication.release.backends.iter().any(|(address, backend)| {
        containers(&backend.machine).is_some_and(|containers| {
            containers
                .values()
                .find(|held| held.id == backend.container)
                .is_none_or(|held| held.endpoint(backend.origin, backend.port.get()).is_some_and(|live| live != SocketAddr::new(address.ip().to_canonical(), address.port())))
        })
    });
    Ok(proxy_changed || backend_changed)
}

pub(crate) fn retained_backends(state: &Snapshot) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> {
    let receipts = active_publications(state).filter_map(|(_, operation)| Publication::recorded(operation).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(grouped(receipts.into_iter().flat_map(|held| held.release.backends.into_values().map(|backend| (backend.machine, [backend.container])))))
}

pub(crate) fn occupied(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let held = active_publications(state).filter_map(|(owner, operation)| Publication::recorded(operation).transpose().map(|held| held.map(|held| (owner, held)))).collect::<Result<Vec<_>, _>>()?;
    Ok(held.into_iter().any(|(owner, held)| owner == machine && !held.release.backends.is_empty() || held.release.backends.values().any(|backend| &backend.machine == machine.name())))
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let observing = serving(docker, &proxy);
    let (routes, sockets) = tokio::join!(observing.loaded(), docker.tcp_peers(&proxy));
    let (routes, sockets) = (routes, sockets.map_err(DeploymentError::from));
    Validated::from(sockets).map2(Validated::from(routes), |sockets, routes| sockets.into_iter().chain(routes.upstreams()).collect()).ok().map_err(DeploymentError::from)
}
