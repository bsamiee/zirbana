use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use tokio::sync::{Mutex, OnceCell};
use zirbana::app::process::Lifecycle;
use zirbana::container::Container;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::hosting::ResourceKind;
use zirbana::names::{Domain, Name};
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::route::{Edge, Visibility};
use zirbana_accounts::Recorded;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::instance;
use zirbana_placement::placement::{Addressed, Intent, Placement};
use zirbana_placement::resources::Run;
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_reverse_proxy::Route;
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_reverse_proxy::traefik::proxy::Switch;
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_service_manager::supervision::Stop;

use self::gateway::{Entry, RESOLVER, running_proxy, serving};
use self::publication::handed_over;
use crate::accounts::Accounts;
use crate::network::connectivity::Paths;
use crate::state::{Claim, Snapshot, claimed};
use crate::{DeploymentError, ownership};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dns;
pub(crate) mod edge;
mod exposure;
mod gateway;
mod publication;

pub use exposure::Exposure;
pub(crate) use gateway::{Gateway, ProxyContainer, account, close};
pub(crate) use publication::{Publication, Published, ROUTES, detach, file, live_backends, occupied, publications, retained_backends};

// --- [VALUES] --------------------------------------------------------------------------

const LOADS_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Backend {
    pub process: ProcessReference,
    pub id: String,
    pub port: NonZero<u16>,
}

#[derive(Clone, Copy)]
enum Served<'placement> {
    Container(&'placement Container<Lifecycle<NonZero<u16>>, Id<{ Kind::Machine }>>),
    Process(&'placement Run),
}

impl<'placement> Served<'placement> {
    fn at(placement: &'placement Placement, address: &Address) -> Option<Self> {
        match address.segments() {
            [Segment::Container(name)] => placement.resources.containers.iter().find(|container| container.id.name() == name).map(Self::Container),
            [Segment::App(app), Segment::Process(process)] => placement.processes.iter().find(|run| run.process.app.name() == app && run.process.process == *process).map(Self::Process),
            _ => None,
        }
    }

    fn machines(self) -> impl Iterator<Item = &'placement Id<{ Kind::Machine }>> {
        match self {
            Self::Container(container) => Either::Left(iter::once(&container.on)),
            Self::Process(run) => Either::Right(run.on.keys().into_iter()),
        }
    }

    fn stops_within(self) -> Duration {
        let (Self::Container(Container { keep, .. }) | Self::Process(Run { keep, .. })) = self;
        keep.stop.within.into()
    }
}

struct Upstream {
    endpoints: NEBTreeSet<SocketAddr>,
    containers: Vec<(Name, String)>,
    stops_within: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Destination<'deployment> {
    zone: &'deployment DnsZone,
    edge: Option<&'deployment Edge>,
}

pub(crate) struct Opened<'deployment> {
    container: String,
    loaded: LoadedConfiguration,
    exposure: Exposure,
    destinations: BTreeMap<&'deployment Domain, Destination<'deployment>>,
    former: BTreeMap<&'deployment Domain, Vec<Entry>>,
    is_certified: bool,
}

pub(crate) struct Ingress<'deployment> {
    pub gateway: Gateway<'deployment>,
    pub claim: &'deployment Claim,
    pub observed: &'deployment Observation,
    pub environment: &'deployment Environment,
    pub placement: &'deployment Placement,
    pub proxy: OnceCell<Opened<'deployment>>,
    pub tunnels: Mutex<BTreeMap<Domain, edge::Entrance>>,
    pub bound: NonZero<usize>,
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

fn destinations<'deployment>(environment: &'deployment Environment, placement: &'deployment Placement) -> BTreeMap<&'deployment Domain, Result<Destination<'deployment>, DeploymentError>> {
    let public = placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public && stated.route.target.declared().is_some());
    let named = public.map(|Addressed { address, route }| (&address.fqdn, [Destination { zone: &address.zone, edge: route.edge.as_ref() }]));
    let hosts = grouped::<_, _, Vec<_>>(named).into_iter().map(|(host, stated)| {
        let agreed = stated.into_iter().all_equal_value().ok();
        (host, agreed.ok_or_else(|| refused(environment.id.name(), format!("the routes of {host} name different DNS zones or edges, and one name leads to one place"))))
    });
    hosts.collect()
}

pub(crate) fn former<'placement>(placement: &'placement Placement, state: &Snapshot) -> Result<BTreeSet<&'placement Domain>, DeploymentError> {
    let public = placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public);
    let leaving = public.map(|Addressed { address, route }| Ok::<_, DeploymentError>(dns::leaves(state, &address.fqdn, route.edge.is_some())?.then_some(&address.fqdn)));
    leaving.filter_map(Result::transpose).collect()
}

pub(crate) fn unreachable(environment: &Environment, placement: &Placement) -> Vec<(Subject, DeploymentError)> {
    let Some(gateway) = &placement.ingress else { return Vec::new() };
    let is_reachable = |machine: &Id<{ Kind::Machine }>| machine == gateway || placement.path(gateway, machine).is_some();
    let unplaced = placement.routes.iter().filter_map(|route| {
        let Some(address) = route.route.target.declared() else {
            let reason = format!("no identity provider runs to answer at {}. Leave its route out, or lead it to an app that signs users in", route.address.fqdn);
            return Some((Segment::Instance(instance(ResourceKind::Identity.into())).into(), refused(environment.id.name(), reason)));
        };
        let is_placed = Served::at(placement, address).is_some_and(|served| served.machines().all(is_reachable));
        let refusal = || refused(gateway.name(), format!("no durable private network from the ingress machine to all backends of {}", route.address.fqdn));
        (!is_placed).then(|| (claimed(address).into(), refusal()))
    });
    let disputed = destinations(environment, placement).into_iter().filter_map(|(host, agreed)| Some((Segment::Route(host.clone()).into(), agreed.err()?)));
    unplaced.chain(disputed).collect()
}

pub(crate) fn origin(paths: &Paths<'_>, machine: &Id<{ Kind::Machine }>) -> Result<Option<IpAddr>, DeploymentError> {
    let mut served = paths.placement.routes.iter().filter_map(|route| Served::at(paths.placement, route.route.target.declared()?));
    let gateway = paths.placement.ingress.as_ref().filter(|gateway| *gateway != machine && served.any(|workload| workload.machines().any(|on| on == machine)));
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
    pub(crate) async fn open(&self, exposure: Exposure, account: Option<&[u8]>, state: &Snapshot) -> Result<(), DeploymentError> {
        let opening = self.proxy.get_or_try_init(async || {
            let agreed = destinations(self.environment, self.placement).into_iter().filter_map(|(host, agreed)| Some((host, agreed.ok()?))).collect::<BTreeMap<_, _>>();
            let (public, former) = (self.environment.public_ingress(&self.placement.routes), former(self.placement, state)?);
            let (container, loaded) = self.gateway.listening(self.observed, &exposure, public, account, public.is_none() && !former.is_empty()).await?;
            let former = former.into_iter().filter_map(|host| {
                let entries = Entry::through(agreed.get(host)?.edge.is_none()).iter().copied();
                Some((host, entries.filter(|&entry| loaded.routes_host(entry.into(), host.as_ref())).collect()))
            });
            let former = former.collect();
            Ok::<_, DeploymentError>(Opened { container, loaded, exposure, destinations: agreed, former, is_certified: public.is_some_and(|public| public.certificates.is_some()) })
        });
        opening.await.map(drop)
    }

    fn opened(&self) -> Result<&Opened<'deployment>, DeploymentError> { self.proxy.get().ok_or_else(|| refused(self.gateway.owner.name(), "the ingress proxy is not running")) }

    pub(crate) async fn connect(&self, tunnel: &Address, held: &Recorded, accounts: &Accounts, within: Duration) -> Result<(), DeploymentError> {
        let proxied = self.opened()?.destinations.iter().filter_map(|(&host, &Destination { zone, edge })| Some((host, zone, edge?)));
        let tunnelled = proxied.filter(|(_, zone, _)| edge::tunnel_of(zone) == *tunnel).collect::<Vec<_>>();
        self.tunnels.lock().await.extend(edge::connected(&self.gateway, self.observed, &tunnelled, accounts, held, within).await?);
        Ok(())
    }

    // --- [ROUTES]

    pub(crate) async fn publish(
        &self,
        file: &str,
        routes: &[&'deployment Addressed],
        engines: impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        backends: &[(Name, Backend)],
        Published { standing, open }: Published,
        record: impl AsyncFnOnce(&Publication) -> Result<(), DeploymentError>,
    ) -> Result<Publication, DeploymentError> {
        let (Opened { container, loaded, exposure, former, is_certified, .. }, owner) = (self.opened()?, self.gateway.owner);
        routes.iter().find_map(|route| exposure.refusal(route)).map_or(Ok(()), Err)?;
        let targets = routes.iter().filter_map(|route| route.route.target.declared()).collect::<BTreeSet<_>>();
        let reading = stream::iter(targets).map(async |address| Ok::<_, DeploymentError>((address, self.upstream(address, &engines, backends).await?)));
        let upstreams = reading.buffer_unordered(self.bound.get()).try_collect::<BTreeMap<_, _>>().await?;
        let configured = configured(routes, &upstreams, former, *is_certified)?;
        let drain_for = upstreams.values().map(|upstream| upstream.stops_within).max().unwrap_or(<Stop>::GRACE);
        let serves = grouped(upstreams.into_values().flat_map(|upstream| upstream.containers).map(|(machine, id)| (machine, [id])));
        let is_wanted = |held: &Publication| (&held.gateway, &held.proxy, &held.routes, &held.backends) == (owner, container, &configured, &serves);
        let is_served = open.is_none() && loaded.serves(file, &configured);
        if let Some(held) = standing.filter(|held| is_served && is_wanted(held)) {
            return Ok(held);
        }
        let serving = serving(self.gateway.docker, container);
        let unfinished = open.filter(|held| held.gateway == *owner).map(|held| held.change);
        let (reached, prepared) = tokio::join!(self.gateway.probe(container, &configured), serving.prepare(file, &configured, loaded, unfinished.as_ref()));
        if let Err(error) = reached {
            let restored = OptionFuture::from(unfinished.as_ref().map(|change| serving.restore(change, LOADS_WITHIN))).await.transpose();
            return DeploymentError::cleaned(Err(error), restored.map(drop));
        }
        let change = prepared?;
        let change = Switch { previous: change.previous.entered_as(&configured), ..change };
        let publication = Publication { gateway: owner.clone(), proxy: container.clone(), change, routes: configured, backends: serves };
        record(&publication).await?;
        handed_over(&serving, &publication.change, &publication.routes, drain_for).await.map(|()| publication)
    }

    async fn upstream(
        &self,
        address: &Address,
        engines: &impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        backends: &[(Name, Backend)],
    ) -> Result<Upstream, DeploymentError> {
        let owner = self.gateway.owner.name();
        let served = Served::at(self.placement, address).ok_or_else(|| refused(owner, format!("{address} has no deployment assignment")))?;
        let sockets = match served {
            Served::Container(container) => {
                let port = container.port.ok_or_else(|| refused(container.on.name(), format!("{address} has no ingress port")))?;
                vec![(container.on.name(), self.gateway.project.container_name(container.id.name()), port)]
            }
            Served::Process(run) => backends.iter().filter(|(_, backend)| backend.process == run.process).map(|(machine, backend)| (machine, backend.id.clone(), backend.port)).collect(),
        };
        let reading = stream::iter(sockets).map(async |(machine, id, port)| self.gateway.endpoint(engines(machine)?, machine, &id, port).await);
        let (endpoints, containers): (BTreeSet<_>, Vec<_>) = reading.buffer_unordered(self.bound.get()).try_collect::<Vec<_>>().await?.into_iter().unzip();
        let endpoints = NEBTreeSet::try_from_set(endpoints).ok_or_else(|| refused(owner, format!("{address} has no ready backend")))?;
        Ok(Upstream { endpoints, containers, stops_within: served.stops_within() })
    }

    // --- [NAMES]

    pub(crate) async fn announce(&self, host: &Domain, accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let Gateway { project, owner, .. } = self.gateway;
        let Opened { container, exposure, destinations, is_certified, .. } = self.opened()?;
        let &Destination { zone, edge } = destinations.get(host).ok_or_else(|| refused(owner.name(), format!("no public route leads {host} here")))?;
        let bound = accounts.zone_client(zone).await?;
        let names = dns::Names { declared: zone, zone: &bound, gateway: owner, owner: ownership::owner(project) };
        if edge.is_some() {
            let entrance = self.tunnels.lock().await.get(host).cloned().ok_or_else(|| refused(owner.name(), format!("the tunnel of {host} is not connected")))?;
            entrance.cache(host, names.owner).await?;
            return Ok(names.publish(vec![entrance.record(host)?], step, state).await?.outputs()?);
        }
        let (serving, hosts) = (serving(self.gateway.docker, container), BTreeSet::from([host.to_string()]));
        if *is_certified && dns::leaves(state, host, false)? {
            let early = Box::pin(serving.certify(RESOLVER, &hosts, step.remaining()? / 8)).await;
            early.map_or_else(|error| tracing::warn!(%host, %error, "no certificate came through the tunnel, so another is ordered once the records lead here"), drop);
            self.claim.admit().await?;
        }
        let ttl = self.environment.ingress.as_ref().and_then(|entry| entry.ttl);
        let published = names.publish(dns::addresses(host, &exposure.public, ttl)?, step, state).await?;
        if *is_certified {
            let certified = Box::pin(serving.certify(RESOLVER, &hosts, step.remaining()? / 2)).await;
            if let Err(error) = certified {
                let earlier = dns::standing(state, &step.change.address)?.filter(|records| !records.is_empty());
                let returning = earlier.map(async |records| {
                    self.claim.admit().await?;
                    names.publish(records, step, state).await
                });
                let returned = OptionFuture::from(returning).await.transpose();
                return DeploymentError::cleaned(Err(error), returned.map(drop));
            }
        }
        Ok(published.outputs()?)
    }
}

fn configured(routes: &[&Addressed], upstreams: &BTreeMap<&Address, Upstream>, former: &BTreeMap<&Domain, Vec<Entry>>, is_certified: bool) -> Result<Routes, DeploymentError> {
    let routes = routes.iter().filter_map(|stated| {
        let (Addressed { route, address }, upstream) = (stated, upstreams.get(stated.route.target.declared()?)?);
        let entry = match (route.visibility, &route.edge, is_certified) {
            (Visibility::Private, ..) => Entry::Private,
            (Visibility::Public, Some(_), _) => Entry::Edge,
            (Visibility::Public, None, false) => Entry::Public,
            (Visibility::Public, None, true) => Entry::Tls,
        };
        let former = former.get(&address.fqdn).filter(|_| route.visibility == Visibility::Public).into_iter().flatten().copied();
        let (path, response_timeout) = (route.path.as_ref().map(AsRef::as_ref), route.timeout.map(Duration::from));
        Some(iter::once(entry).chain(former).map(move |through| Route { host: address.fqdn.as_ref(), path, listener: through.listener(), backends: &upstream.endpoints, response_timeout }))
    });
    Ok(Routes::new(routes.flatten())?)
}

pub(crate) async fn active_public(docker: &Docker, project: &Project, host: &Domain) -> Result<bool, DeploymentError> {
    let Some(proxy) = running_proxy(docker, project).await? else { return Ok(false) };
    let active = proxy.loaded().await?;
    Ok([Entry::Public, Entry::Tls, Entry::Edge].into_iter().any(|entry| active.routes_host(entry.into(), host.as_ref())))
}

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }
