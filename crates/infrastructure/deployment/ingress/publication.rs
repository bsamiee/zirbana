use core::net::SocketAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::{Docker, Project};
use zirbana_reverse_proxy::traefik::proxy::{Drain, HandOverError, Switch};
use zirbana_reverse_proxy::traefik::{Proxy, Routes};
use zirbana_service_manager::supervision::Stop;

use super::LOADS_WITHIN;
use super::gateway::{ProxyContainer, running_proxy};
use crate::DeploymentError;
use crate::errors::both;
use crate::host::processors;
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
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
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
        Ok(Drain { routed, connected }) => {
            if !(routed.is_empty() && connected.is_empty()) {
                tracing::warn!(file = change.file, ?routed, ?connected, within = ?drain_for, "backends close although another file routes to them or they still hold connections");
            }
            Ok(())
        }
        Err(HandOverError::Unobserved(failure)) => Err(failure.during("see which connections the previous backends still hold, while the new routes serve")),
        Err(HandOverError::Returned { failure, drain }) => DeploymentError::cleaned(Err(failure), drain.map(drop)),
        Err(HandOverError::Unrestored { failure, restoring }) => DeploymentError::cleaned(Err(failure), Err(restoring)),
    }
}

pub(crate) async fn detach(project: &Project, docker: &Docker, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
    let Some(proxy) = running_proxy(docker, project).await? else { return Ok(()) };
    let (loaded, emptied) = (proxy.loaded().await?, Routes::default());
    let files = publications(state)?.into_iter().filter(|(_, held)| held.gateway == *machine && !held.is_empty()).map(|(_, held)| held.change.file).collect::<BTreeSet<_>>();
    let emptying = stream::iter(files).map(async |file| handed_over(&proxy, &proxy.prepare(&file, &emptied, &loaded, None).await?, &emptied, <Stop>::GRACE).await);
    DeploymentError::all(emptying.buffer_unordered(processors().get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
}

pub(crate) fn file(owner: &Address, published: &[(Address, Publication)]) -> String {
    let stem = owner.to_string().replace([':', '/'], "-");
    match published.iter().find(|(held, _)| held == owner) {
        Some((_, held)) => held.change.file.clone(),
        None if published.iter().any(|(_, held)| held.change.file == stem) => format!("{stem}-{}", Uuid::new_v4().simple()),
        None => stem,
    }
}

// --- [RECORDS]

pub(crate) fn publications(state: &Snapshot) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let held = state.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request)));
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
    let Some(proxy) = running_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let (loaded, connected) = tokio::join!(proxy.loaded(), docker.tcp_peers(&proxy.host.container));
    let (loaded, connected) = both(loaded, connected.map_err(DeploymentError::from))?;
    Ok(loaded.upstreams().chain(connected).collect())
}
