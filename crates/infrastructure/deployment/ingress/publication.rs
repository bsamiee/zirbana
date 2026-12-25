use core::net::SocketAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use validated::Validated;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::{Docker, Project};
use zirbana_reverse_proxy::traefik::proxy::{HandOverError, Switch};
use zirbana_reverse_proxy::traefik::{Proxy, Routes};

use super::gateway::{ProxyContainer, retained_proxy, serving};
use super::{LEAVES_WITHIN, LOADS_WITHIN};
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

// --- [FILES]

pub(super) async fn handed_over(serving: &Proxy<ProxyContainer<'_>>, change: &Switch, routes: &Routes, drain_for: Duration) -> Result<(), DeploymentError> {
    match serving.hand_over(change, routes, LOADS_WITHIN, drain_for).await {
        Ok(drain) => {
            if !drain.connected.is_empty() {
                tracing::warn!(backends = ?drain.connected, "the drain deadline passed and retiring backends can close");
            }
            Ok(())
        }
        Err(HandOverError::Unobserved(failure) | HandOverError::Returned { failure, .. }) => Err(failure),
        Err(HandOverError::Unrestored { failure, restoring }) => DeploymentError::cleaned(Err(failure), Err(restoring)),
    }
}

pub(crate) async fn detach(project: &Project, docker: &Docker, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(()) };
    let (serving, emptied) = (serving(docker, &proxy), Routes::default());
    let loaded = serving.loaded().await?;
    let files = publications(state)?.into_iter().filter(|(_, held)| held.gateway == *machine && !held.is_empty()).map(|(_, held)| held.change.file).collect::<BTreeSet<_>>();
    for file in files {
        handed_over(&serving, &serving.prepare(&file, &emptied, &loaded, None).await?, &emptied, LEAVES_WITHIN).await?;
    }
    Ok(())
}

pub(crate) fn file(owner: &Address, published: &[(Address, Publication)]) -> String {
    let current = published.iter().find(|(held, _)| held == owner).map(|(_, held)| held.change.file.clone());
    let stem = owner.to_string().replace([':', '/'], "-");
    current.unwrap_or_else(|| {
        let taken = published.iter().map(|(_, held)| held.change.file.as_str()).collect::<BTreeSet<_>>();
        (1..=taken.len()).rev().map(|index| format!("{stem}-{index}")).chain([stem.clone()]).rfind(|name| !taken.contains(name.as_str())).unwrap_or(stem)
    })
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

pub(crate) fn retained_backends(state: &Snapshot) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> { Ok(grouped(publications(state)?.into_iter().flat_map(|(_, held)| held.backends))) }

pub(crate) fn occupied(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    Ok(publications(state)?.into_iter().any(|(_, held)| held.gateway == *machine && !held.backends.is_empty() || held.backends.contains_key(machine.name())))
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let observing = serving(docker, &proxy);
    let (routes, sockets) = tokio::join!(observing.loaded(), docker.tcp_peers(&proxy));
    let sockets = Validated::from(sockets.map_err(DeploymentError::from));
    sockets.map2(Validated::from(routes), |sockets, routes| sockets.into_iter().chain(routes.upstreams()).collect()).ok().map_err(DeploymentError::from)
}
