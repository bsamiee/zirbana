use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use validated::Validated;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::{Docker, Project};
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_reverse_proxy::traefik::proxy::{Drain, Switch};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;

use super::gateway::{Gateway, retained_proxy, serving};
use super::{LEAVES_WITHIN, LOADS_WITHIN, refused};
use crate::DeploymentError;
use crate::record::Identified;
use crate::release::{Running, evidence};
use crate::state::Snapshot;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ROUTES: &str = "routes";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    pub gateway: Id<{ Kind::Machine }>,
    pub proxy: String,
    pub change: Switch,
    pub routes: Routes,
    #[serde_as(as = "BTreeMap<Identified<{ Kind::Machine }>, _>")]
    pub backends: BTreeMap<Name, BTreeSet<String>>,
}

impl Publication {
    pub(crate) fn is_empty(&self) -> bool { self.routes == Routes::default() }
}

#[derive(Debug, Default)]
pub(crate) struct Published {
    pub standing: Option<Publication>,
    pub open: Option<Publication>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SWITCHING]

impl Gateway<'_> {
    pub(super) async fn switch(
        &self,
        (proxy, loaded): (&str, Option<&LoadedConfiguration>),
        (file, routes, backends): (&str, Routes, BTreeMap<Name, BTreeSet<String>>),
        Published { standing, open }: Published,
        record: impl AsyncFnOnce(&Publication) -> Result<(), DeploymentError>,
        (drain_for, bound): (Duration, NonZero<usize>),
    ) -> Result<Publication, DeploymentError> {
        let serving = serving(self.docker, proxy);
        let installed = serving.installed(file).await?.unwrap_or_default();
        let is_wanted = |held: &Publication| (&held.gateway, held.proxy.as_str(), &held.routes, &held.backends) == (self.owner, proxy, &routes, &backends);
        let is_served = open.is_none() && installed == routes && loaded.is_some_and(|loaded| routes.are_loaded(loaded));
        if let Some(held) = standing.filter(|held| is_served && is_wanted(held)) {
            return Ok(held);
        }
        let publication = match open.filter(|held| held.gateway == *self.owner) {
            Some(held) if is_wanted(&held) && (installed == routes || installed == held.change.previous) => held,
            earlier => {
                let prepared = serving.prepare(file, &routes).await?;
                let change = match earlier {
                    Some(held) => Switch { previous: held.change.previous, ..prepared },
                    None => prepared,
                };
                let publication = Publication { gateway: self.owner.clone(), proxy: proxy.to_owned(), change, routes, backends };
                record(&publication).await?;
                publication
            }
        };
        let switched = async {
            self.probe(proxy, &publication.routes, bound).await?;
            serving.switch(&publication.change, &publication.routes, LOADS_WITHIN).await
        };
        if let Err(error) = switched.await {
            return DeploymentError::cleaned(Err(error), serving.restore(&publication.change, &publication.routes, LOADS_WITHIN).await);
        }
        match serving.drain(&publication.change, drain_for).await {
            Ok(Drain::Disconnected) => (),
            unfinished => tracing::warn!(backends = ?publication.change.retired, error = ?unfinished.err(), "the drain deadline passed and retiring backends can close"),
        }
        Ok(publication)
    }

    pub(crate) async fn restore(&self, Publication { change, routes, .. }: &Publication) -> Result<(), DeploymentError> {
        match retained_proxy(self.docker, self.project).await? {
            Some(proxy) => serving(self.docker, &proxy).restore(change, routes, LOADS_WITHIN).await,
            None => Ok(()),
        }
    }

    async fn probe(&self, proxy: &str, routes: &Routes, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let reached = self.docker.reachable_from(proxy, &routes.upstreams().collect(), bound, LOADS_WITHIN).await;
        let failed = reached.into_iter().find_map(|(endpoint, result)| Some((endpoint, result.err()?)));
        failed.map_or(Ok(()), |(endpoint, source)| Err(refused(self.owner.name(), format!("the ingress network cannot reach its backend {endpoint}: {source}"))))
    }
}

pub(crate) fn file(owner: &Address, published: &[(Address, Publication)]) -> String {
    let current = published.iter().find(|(held, _)| held == owner).map(|(_, held)| held.change.file.clone());
    let stem = owner.to_string().replace([':', '/'], "-");
    current.unwrap_or_else(|| {
        let taken = published.iter().map(|(_, held)| held.change.file.as_str()).collect::<BTreeSet<_>>();
        (1..=taken.len()).rev().map(|index| format!("{stem}-{index}")).chain([stem.clone()]).rfind(|name| !taken.contains(name.as_str())).unwrap_or(stem)
    })
}

pub(crate) async fn detach(project: &Project, docker: &Docker, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
    let gateway = Gateway::new(docker, project, machine);
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(()) };
    for file in published(state, machine)? {
        gateway.switch((&proxy, None), (&file, Routes::default(), BTreeMap::new()), Published::default(), async |_| Ok(()), (LEAVES_WITHIN, crate::host::processors())).await?;
    }
    Ok(())
}

// --- [RECORDS]

pub(crate) fn publications(state: &Snapshot) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let held = state.records.iter().flat_map(|(address, record)| record.standing.iter().chain(record.open()).map(move |request| (address, request)));
    let held = held.map(|(address, request)| {
        let publication = match address.segments() {
            [Segment::App(_), Segment::Release] => Running::read(request)?.and_then(|running| running.routes),
            [Segment::Container(_), Segment::Ingress] => evidence(request, ROUTES)?,
            _ => None,
        };
        Ok(address.parent().zip(publication))
    });
    held.filter_map(Result::transpose).collect()
}

fn published(state: &Snapshot, on: &Id<{ Kind::Machine }>) -> Result<BTreeSet<String>, DeploymentError> {
    Ok(publications(state)?.into_iter().filter(|(_, held)| held.gateway == *on && !held.is_empty()).map(|(_, held)| held.change.file).collect())
}

pub(crate) fn retained_backends(state: &Snapshot) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> { Ok(grouped(publications(state)?.into_iter().flat_map(|(_, held)| held.backends))) }

pub(crate) fn occupied(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    Ok(publications(state)?.into_iter().any(|(_, held)| held.gateway == *machine && !held.backends.is_empty() || held.backends.contains_key(machine.name())))
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let observing = serving(docker, &proxy);
    let (routes, sockets) = tokio::join!(observing.loaded(), docker.tcp_peers(&proxy));
    let (routes, sockets) = (routes, sockets.map_err(DeploymentError::from));
    Validated::from(sockets).map2(Validated::from(routes), |sockets, routes| sockets.into_iter().chain(routes.upstreams()).collect()).ok().map_err(DeploymentError::from)
}
