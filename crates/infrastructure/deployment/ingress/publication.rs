use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use validated::Validated;
use zirbana::errors::grouped;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::{Docker, Project};
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_reverse_proxy::traefik::proxy::{Drain, Switch};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_state::records::Revision;

use super::gateway::{Gateway, proxy_name, retained_proxy, serving};
use super::{LEAVES_WITHIN, LOADS_WITHIN, refused};
use crate::DeploymentError;
use crate::inventory::Inventory;
use crate::journal::{NativeReceipt, Operation, OperationAction, OperationId, OperationOutcome, OperationTarget};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Publication {
    pub proxy: String,
    pub change: Switch,
    pub release: Release,
}

#[derive(Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Release {
    pub configuration: Routes,
    pub backends: BTreeMap<SocketAddr, BackendLocation>,
    pub names: BTreeSet<Domain>,
    pub domains: BTreeSet<Domain>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct BackendLocation {
    pub machine: Name,
    pub container: String,
    pub port: NonZero<u16>,
    pub origin: Option<IpAddr>,
}

pub(super) enum Expected<'routes> {
    Loaded(&'routes LoadedConfiguration),
    Released(Option<&'routes Routes>),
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SWITCHING]

impl Gateway<'_> {
    pub(crate) fn publication(&self, owner: &Address, revision: Revision) -> OperationId {
        OperationId { revision, target: OperationTarget::Ingress { machine: self.owner.clone(), owner: owner.clone() }, action: OperationAction::Publish }
    }

    pub(super) async fn switch(
        &self,
        proxy: &str,
        (owner, release): (&Address, Release),
        expected: Expected<'_>,
        (claim, revision): (&Claim, Revision),
        (drain_for, bound): (Duration, NonZero<usize>),
    ) -> Result<(), DeploymentError> {
        let (id, file, serving) = (self.publication(owner, revision), file(owner), serving(self.docker, proxy));
        claim.intend(&id, Timestamp::now(), Some(self.owner.clone())).await?;
        let state = claim.state();
        let operation = state.journal().require(&id)?;
        let settled = operation.outcome() == Some(&OperationOutcome::Applied);
        let recorded = Publication::recorded(operation)?;
        let installed = serving.installed(&file).await?.unwrap_or_default();
        let publication = match recorded {
            Some(held) if held.proxy == proxy && held.release == release && installed == release.configuration => {
                let is_loaded = matches!(expected, Expected::Loaded(loaded) if release.configuration.are_loaded(loaded));
                if settled && is_loaded {
                    return Ok(());
                }
                held
            }
            Some(held) if !settled && held.proxy == proxy && held.release == release && installed == held.change.previous => held,
            Some(held) if settled || installed != held.change.previous => return Err(refused(self.owner.name(), format!("the routes of {owner} changed after they were published"))),
            unsent => {
                if let Expected::Released(Some(before)) = expected {
                    before.are_loaded(&serving.loaded().await?).ok_or_else(|| refused(self.owner.name(), "the live ingress configuration drifted from the recorded release"))?;
                }
                let prepared = Publication { proxy: proxy.to_owned(), change: serving.prepare(&file, &release.configuration).await?, release };
                if unsent.is_some() {
                    claim.update(|draft| draft.journal_mut().replace(&id, &id, Timestamp::now(), Some(self.owner.clone()))).await?;
                }
                claim.receive(&id, NativeReceipt::Route { state: serde_json::to_value(&prepared)? }).await?;
                prepared
            }
        };
        let routes = &publication.release.configuration;
        let switched = async {
            self.probe(proxy, routes, bound).await?;
            serving.switch(&publication.change, routes, LOADS_WITHIN).await
        };
        if let Err(error) = switched.await {
            return DeploymentError::cleaned(Err(error), serving.restore(&publication.change, routes, LOADS_WITHIN).await);
        }
        match serving.drain(&publication.change, drain_for).await {
            Ok(Drain::Disconnected) => (),
            unfinished => tracing::warn!(backends = ?publication.change.retired, error = ?unfinished.err(), "the drain deadline passed and retiring backends can close"),
        }
        Ok(())
    }

    pub(crate) async fn commit(&self, owner: &Address, (claim, revision): (&Claim, Revision)) -> Result<(), DeploymentError> {
        let id = self.publication(owner, revision);
        let is_open = claim.state().journal().get(&id).is_some_and(|held| held.outcome().is_none());
        if is_open { Ok(claim.complete(&id, NativeReceipt::Route { state: serde_json::Value::Null }, Timestamp::now()).await?) } else { Ok(()) }
    }

    pub(crate) async fn restore(&self, id: &OperationId, claim: &Claim, reason: String) -> Result<(), DeploymentError> {
        let state = claim.state();
        let Some(operation) = state.journal().get(id).filter(|held| held.outcome().is_none()) else { return Ok(()) };
        if let Some(Publication { change, release, .. }) = Publication::recorded(operation)?
            && let Some(proxy) = retained_proxy(self.docker, self.project).await?
        {
            serving(self.docker, &proxy).restore(&change, &release.configuration, LOADS_WITHIN).await?;
        }
        Ok(claim.finish(id, OperationOutcome::Rejected { reason }, Timestamp::now()).await?)
    }

    pub(crate) async fn restore_unfinished(&self, claim: &Claim, revision: Revision) -> Vec<(Address, DeploymentError)> {
        let state = claim.state();
        let unfinished = state.journal().unsettled().filter_map(|(id, _)| match (&id.target, id.action) {
            (OperationTarget::Ingress { machine, owner }, OperationAction::Publish) if machine == self.owner && id.revision != revision => Some((id, owner)),
            _ => None,
        });
        let restoring = unfinished.map(async |(id, owner)| Some((owner.child(Segment::Ingress), self.restore(id, claim, format!("release {revision} replaces it")).await.err()?)));
        join_all(restoring).await.into_iter().flatten().collect()
    }

    async fn probe(&self, proxy: &str, routes: &Routes, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let reached = self.docker.reachable_from(proxy, &routes.upstreams().collect(), bound, LOADS_WITHIN).await;
        let failed = reached.into_iter().find_map(|(endpoint, result)| Some((endpoint, result.err()?)));
        failed.map_or(Ok(()), |(endpoint, source)| Err(refused(self.owner.name(), format!("the ingress network cannot reach its backend {endpoint}: {source}"))))
    }
}

pub(super) fn file(owner: &Address) -> String { owner.to_string().replace([':', '/'], "-") }

pub(crate) async fn detach(project: &Project, docker: &Docker, machine: &Id<{ Kind::Machine }>, claim: &Claim, revision: Revision) -> Result<(), DeploymentError> {
    let gateway = Gateway::new(docker, project, machine);
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(()) };
    for owner in published(&claim.state(), machine)? {
        gateway.switch(&proxy, (&owner, Release::default()), Expected::Released(None), (claim, revision), (LEAVES_WITHIN, crate::host::processors())).await?;
        gateway.commit(&owner, (claim, revision)).await?;
    }
    Ok(())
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

fn active_publications(state: &Snapshot) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, &Address, &Operation)> {
    let publications = state.journal().iter().filter_map(|(id, operation)| match (&id.target, id.action) {
        (OperationTarget::Ingress { machine, owner }, OperationAction::Publish) => Some(((machine, owner), operation)),
        _ => None,
    });
    let standing = publications.filter(|(_, operation)| !matches!(operation.outcome(), Some(OperationOutcome::Rejected { .. }))).collect::<Vec<_>>();
    let latest = standing.iter().filter(|(_, operation)| operation.outcome().is_some()).map(|(target, operation)| (*target, operation.sequence())).into_grouping_map().max();
    standing
        .into_iter()
        .filter(move |(target, operation)| operation.outcome().is_none() || latest.get(target) == Some(&operation.sequence()))
        .map(|((machine, owner), operation)| (machine, owner, operation))
}

pub(crate) fn published(state: &Snapshot, on: &Id<{ Kind::Machine }>) -> Result<BTreeSet<Address>, DeploymentError> {
    let held = active_publications(state).filter(|(machine, ..)| *machine == on).filter_map(|(_, owner, operation)| Publication::recorded(operation).map(|held| Some((owner, held?))).transpose());
    let held = held.filter_ok(|(_, held)| held.release != Release::default()).map_ok(|(owner, _)| owner.clone());
    held.collect()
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
    let receipts = active_publications(state).filter_map(|(.., operation)| Publication::recorded(operation).transpose()).collect::<Result<Vec<_>, _>>()?;
    Ok(grouped(receipts.into_iter().flat_map(|held| held.release.backends.into_values().map(|backend| (backend.machine, [backend.container])))))
}

pub(crate) fn occupied(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    let held = active_publications(state).filter_map(|(owner, _, operation)| Publication::recorded(operation).transpose().map(|held| held.map(|held| (owner, held)))).collect::<Result<Vec<_>, _>>()?;
    Ok(held.into_iter().any(|(owner, held)| owner == machine && !held.release.backends.is_empty() || held.release.backends.values().any(|backend| &backend.machine == machine.name())))
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let observing = serving(docker, &proxy);
    let (routes, sockets) = tokio::join!(observing.loaded(), docker.tcp_peers(&proxy));
    let (routes, sockets) = (routes, sockets.map_err(DeploymentError::from));
    Validated::from(sockets).map2(Validated::from(routes), |sockets, routes| sockets.into_iter().chain(routes.upstreams()).collect()).ok().map_err(DeploymentError::from)
}
