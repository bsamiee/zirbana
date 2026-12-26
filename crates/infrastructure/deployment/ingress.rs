use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as};
use tokio::sync::Mutex;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::hosting::ResourceKind;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Edge, Hostname, Visibility};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_docker::{Docker, Project, projects::Observation};
use zirbana_placement::catalog::instance;
use zirbana_placement::placement::{Addressed, Intent, Placement};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_reverse_proxy::Route;
use zirbana_reverse_proxy::traefik::proxy::{Drain, HandOverError, Switch};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::traefik::{Proxy, Routes};
use zirbana_service_manager::supervision::Stop;

use self::gateway::{Entry, RESOLVER, running_proxy};
use crate::release::{Running, evidence};
use crate::state::{Claim, Snapshot, claimed};
use crate::{DeploymentError, ownership};
use crate::{accounts::Accounts, application::process::Launch, errors::both, host::processors, network::connectivity::Paths};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dns;
pub(crate) mod edge;
mod gateway;

// --- [VALUES] --------------------------------------------------------------------------

const LOADS_WITHIN: Duration = Duration::from_mins(1);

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

pub(crate) struct Ingress<'deployment> {
    gateway: Gateway<'deployment>,
    claim: &'deployment Claim,
    observed: &'deployment Observation,
    environment: &'deployment Environment,
    placement: &'deployment Placement,
    exposure: Exposure,
    proxy: Proxy<ProxyContainer<'deployment>>,
    loaded: LoadedConfiguration,
    former: BTreeMap<&'deployment Domain, Vec<Entry>>,
    is_certified: bool,
    tunnels: Mutex<BTreeMap<Address, String>>,
    bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn declares(intent: &Intent, address: &Address) -> bool {
    match address.segments() {
        [Segment::Route(host)] => intent.routes.iter().any(|route| route.route.visibility == Visibility::Public && route.address.fqdn == *host),
        _ => intent.dependencies.declares(address),
    }
}

pub(crate) fn routed(placement: &Placement) -> BTreeMap<Address, Vec<&Addressed>> { grouped(placement.routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?), [route])))) }

fn served<'placement>(placement: &'placement Placement, workload: &Address) -> Option<(Vec<&'placement Id<{ Kind::Machine }>>, Duration)> {
    let containers = placement.resources.containers.iter().filter(|held| Address::from(&held.id) == *workload).map(|held| (vec![&held.on], &held.keep));
    let processes = placement.processes.iter().filter(|run| Address::from(&run.process) == *workload).map(|run| (run.on.keys().into_iter().collect(), &run.keep));
    containers.chain(processes).next().map(|(on, keep)| (on, keep.stop.within.into()))
}

pub(crate) fn unreachable(environment: &Environment, placement: &Placement) -> Vec<(Subject, DeploymentError)> {
    let Some(gateway) = &placement.ingress else { return Vec::new() };
    let is_reachable = |machine: &Id<{ Kind::Machine }>| machine == gateway || placement.path(gateway, machine).is_some();
    let unplaced = placement.routes.iter().filter_map(|route| {
        let Some(address) = route.route.target.declared() else {
            let reason = format!("no identity provider runs to answer at {}. Leave its route out, or lead it to an app that signs users in", route.address.fqdn);
            return Some((Segment::Instance(instance(ResourceKind::Identity.into())).into(), refused(environment.id.name(), reason)));
        };
        let is_placed = served(placement, address).is_some_and(|(on, _)| on.into_iter().all(is_reachable));
        let refusal = || refused(gateway.name(), format!("no durable private network from the ingress machine to all backends of {}", route.address.fqdn));
        (!is_placed).then(|| (claimed(address).into(), refusal()))
    });
    unplaced.collect()
}

pub(crate) fn origin(paths: &Paths<'_>, machine: &Id<{ Kind::Machine }>) -> Result<Option<IpAddr>, DeploymentError> {
    let mut serving = paths.placement.routes.iter().filter_map(|route| served(paths.placement, route.route.target.declared()?));
    let gateway = paths.placement.ingress.as_ref().filter(|gateway| *gateway != machine && serving.any(|(on, _)| on.contains(&machine)));
    Ok(gateway.map(|gateway| paths.between(gateway, machine)).transpose()?.map(|addresses| *addresses.first()))
}

pub(crate) fn owner(placement: &Placement, state: &Snapshot) -> Result<Option<Id<{ Kind::Machine }>>, DeploymentError> {
    match &placement.ingress {
        None => Ok(publications(state)?.into_iter().find(|(_, held)| !held.is_empty()).map(|(_, held)| held.gateway)),
        assigned => Ok(assigned.clone()),
    }
}

// --- [ENTRANCE]

impl<'deployment> Ingress<'deployment> {
    pub(crate) async fn open(
        gateway: Gateway<'deployment>,
        claim: &'deployment Claim,
        observed: &'deployment Observation,
        (environment, placement): (&'deployment Environment, &'deployment Placement),
        exposure: Exposure,
        account: Option<&[u8]>,
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
        let (public, leaving) = (environment.public_ingress(&placement.routes), dns::former(placement, &claim.state())?);
        let (proxy, loaded) = gateway.listening(observed, &exposure, public, account, public.is_none() && !leaving.is_empty()).await?;
        let former = placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public && leaving.contains(&stated.address.fqdn));
        let former = former.map(|Addressed { address: Hostname { fqdn, .. }, route }| {
            let entries: &[Entry] = if route.edge.is_some() { &[Entry::Public, Entry::Tls] } else { &[Entry::Edge] };
            (fqdn, entries.iter().copied().filter(|&entry| loaded.routes_host(entry.into(), fqdn.as_ref())).collect())
        });
        let (former, is_certified) = (former.collect(), public.is_some_and(|public| public.certificates.is_some()));
        Ok(Self { gateway, claim, observed, environment, placement, exposure, proxy, loaded, former, is_certified, tunnels: Mutex::default(), bound })
    }

    // --- [ROUTES]

    pub(crate) async fn publish(
        &self,
        file: &str,
        routes: &[&Addressed],
        engines: impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        launched: &[(Name, Launch)],
        Published { standing, open }: Published,
        record: impl AsyncFnOnce(&Publication) -> Result<(), DeploymentError>,
    ) -> Result<Publication, DeploymentError> {
        let Self { gateway, placement, exposure, proxy, loaded, .. } = self;
        routes.iter().find_map(|route| exposure.refusal(route)).map_or(Ok(()), Err)?;
        let targets = routes.iter().filter_map(|route| route.route.target.declared()).collect::<BTreeSet<_>>();
        let containers = placement.resources.containers.iter().map(|held| (Address::from(&held.id), held.on.name(), Some(gateway.project.container_name(held.id.name())), held.port));
        let processes = launched.iter().map(|(on, launch)| (Address::from(&launch.reference), on, launch.id.clone(), launch.port));
        let sockets = containers.chain(processes).filter_map(|(address, on, id, port)| targets.contains(&address).then_some((address, on, id?, port?)));
        let reading = stream::iter(sockets.collect::<Vec<_>>()).map(async |(address, on, id, port)| {
            let (endpoint, id) = gateway.endpoint(engines(on)?, &id, port).await?;
            Ok::<_, DeploymentError>(((address, [endpoint]), (on.clone(), [id])))
        });
        let (endpoints, backends): (Vec<_>, Vec<_>) = reading.buffer_unordered(self.bound.get()).try_collect::<Vec<_>>().await?.into_iter().unzip();
        let (mut endpoints, backends) = (grouped::<_, _, BTreeSet<_>>(endpoints), grouped(backends));
        let upstreams = targets.iter().map(|&address| {
            let ready = endpoints.remove(address).and_then(NEBTreeSet::try_from_set);
            ready.map(|ready| (address, ready)).ok_or_else(|| refused(gateway.owner.name(), format!("{address} has no ready backend")))
        });
        let configured = self.configured(routes, &upstreams.collect::<Result<_, _>>()?)?;
        if let Some(held) = standing
            && open.is_none()
            && loaded.serves(file, &configured)
            && (&held.gateway, &held.proxy, &held.routes, &held.backends) == (gateway.owner, &proxy.host.container, &configured, &backends)
        {
            return Ok(held);
        }
        let unfinished = open.filter(|held| held.gateway == *gateway.owner).map(|held| held.change);
        let (reached, prepared) = tokio::join!(gateway.probe(&proxy.host.container, &configured), proxy.prepare(file, &configured, loaded, unfinished.as_ref()));
        if let Err(error) = reached {
            let restored = OptionFuture::from(unfinished.as_ref().map(|change| proxy.restore(change, LOADS_WITHIN))).await.transpose();
            return DeploymentError::cleaned(Err(error), restored.map(drop));
        }
        let change = prepared?;
        let change = Switch { previous: change.previous.with_additional_entry_points(&configured), ..change };
        let publication = Publication { gateway: gateway.owner.clone(), proxy: proxy.host.container.clone(), change, routes: configured, backends };
        record(&publication).await?;
        let drain_for = targets.iter().filter_map(|address| served(placement, address)).map(|(_, stops_within)| stops_within).max().unwrap_or(<Stop>::GRACE);
        handed_over(proxy, &publication.change, &publication.routes, drain_for).await.map(|()| publication)
    }

    fn configured(&self, routes: &[&Addressed], upstreams: &BTreeMap<&Address, NEBTreeSet<SocketAddr>>) -> Result<Routes, DeploymentError> {
        let routes = routes.iter().filter_map(|Addressed { route, address }| {
            let backends = upstreams.get(route.target.declared()?)?;
            let stated = match (route.visibility, &route.edge) {
                (Visibility::Private, _) => Entry::Private,
                (Visibility::Public, Some(_)) => Entry::Edge,
                (Visibility::Public, None) if self.is_certified => Entry::Tls,
                (Visibility::Public, None) => Entry::Public,
            };
            let former = self.former.get(&address.fqdn).filter(|_| route.visibility == Visibility::Public).into_iter().flatten().copied();
            let (path, response_timeout) = (route.path.as_ref().map(AsRef::as_ref), route.timeout.map(Duration::from));
            let through = move |entry: Entry| Route { host: address.fqdn.as_ref(), path, entry_point: entry.into(), terminates_tls: matches!(entry, Entry::Tls), backends, response_timeout };
            Some(iter::once(stated).chain(former).map(through))
        });
        Ok(Routes::new(routes.flatten())?)
    }

    // --- [NAMES]

    pub(crate) async fn announce(&self, host: &Domain, accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let owner = self.gateway.owner.name();
        let stated = self.placement.routes.iter().find(|stated| stated.route.visibility == Visibility::Public && stated.address.fqdn == *host);
        let Addressed { address: Hostname { zone: declared, .. }, route } = stated.ok_or_else(|| refused(owner, format!("no public route leads {host} here")))?;
        let zone = &accounts.zone_client(declared).await?;
        if let Some(Edge::Tunnel(tunnel)) = &route.edge {
            let hostname = self.tunnels.lock().await.get(&edge::tunnel_of(declared)).cloned().ok_or_else(|| refused(owner, format!("the tunnel of {host} is not connected")))?;
            if let Some(rules) = accounts.cache_rules(declared, zone.zone())? {
                let project = ownership::owner(self.gateway.project);
                if tunnel.cache { rules.respect_origin(host.as_ref(), project).await } else { rules.withdraw(host.as_ref(), project).await }?;
            }
            let record = RecordSet::parse(host.as_ref(), "CNAME", Ttl::Automatic, [hostname.as_str()])?.proxied()?;
            return Ok(self.publish_records((declared, zone), vec![record], step, state).await?.outputs()?);
        }
        let hosts = BTreeSet::from([host.to_string()]);
        if self.is_certified && self.former.contains_key(host) {
            let early = Box::pin(self.proxy.certify(RESOLVER, &hosts, step.remaining()? / 8)).await;
            early.map_or_else(|error| tracing::warn!(%host, %error, "no certificate came through the tunnel, so another is ordered once the records lead here"), drop);
        }
        let published = self.publish_records((declared, zone), dns::addresses(self.environment, host, &self.exposure.public)?, step, state).await?;
        if self.is_certified
            && let Err(error) = Box::pin(self.proxy.certify(RESOLVER, &hosts, step.remaining()? / 2)).await
        {
            let returned = match dns::standing(state, &step.change.address)? {
                none if none.is_empty() => Ok(()),
                earlier => self.publish_records((declared, zone), earlier, step, state).await.map(drop),
            };
            return DeploymentError::cleaned(Err(error), returned);
        }
        Ok(published.outputs()?)
    }
}

async fn handed_over(proxy: &Proxy<ProxyContainer<'_>>, change: &Switch, routes: &Routes, drain_for: Duration) -> Result<(), DeploymentError> {
    match proxy.hand_over(change, routes, LOADS_WITHIN, drain_for).await {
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

pub(crate) fn file(owner: &Address, published: &[(Address, Publication)]) -> String {
    let stem = owner.to_string().replace([':', '/'], "-");
    match published.iter().find(|(held, _)| held == owner) {
        Some((_, held)) => held.change.file.clone(),
        None if published.iter().any(|(_, held)| held.change.file == stem) => format!("{stem}-{}", Uuid::new_v4().simple()),
        None => stem,
    }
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

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use gateway::Exposure;
pub(crate) use gateway::{Gateway, ProxyContainer, account, close, restore};
