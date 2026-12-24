use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Mutex, PoisonError};

use backon::{ConstantBuilder, Retryable};
use bollard::models::ContainerInspectResponse;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use tokio::sync::OnceCell;
use tokio::time::{Instant, timeout_at};
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::names::{Domain, Name};
use zirbana::provider::DnsZone;
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana::route::{Acme, Edge, Target, Visibility};
use zirbana_accounts::Recorded;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Docker, Label, Project};
use zirbana_placement::placement::{AddressedRoute, Placement};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::{Listener, Route};
use zirbana_state::records::Revision;

use self::gateway::{Entry, RESOLVER, retained_proxy, serving};
use self::publication::{BackendLocation, Expected, Release, backend_locations};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::journal::OperationTarget;
use crate::network::connectivity::Paths;
use crate::ownership::{self, WorkloadLabel, labelled};
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dns;
pub(crate) mod edge;
mod gateway;
mod publication;
mod repair;
mod rollback;

pub(crate) use gateway::{Gateway, ProxyContainer};
pub(crate) use publication::{detach, live_backends, occupied, published, recreated, retained_backends};
pub(crate) use repair::repair;
pub(crate) use rollback::{rollback, rollback_machines, rollback_source};

// --- [VALUES] --------------------------------------------------------------------------

const LEAVES_WITHIN: Duration = Duration::from_secs(10);

const LOADS_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Backend {
    pub process: ProcessReference,
    pub id: String,
    pub port: NonZero<u16>,
}

#[derive(Clone, Copy)]
pub(crate) struct ContainerScope<'release> {
    pub origin: Option<IpAddr>,
    pub routed: &'release BTreeSet<Id<{ Kind::Container }>>,
    pub retained: Option<&'release BTreeSet<String>>,
}

impl ContainerScope<'_> {
    pub(crate) fn protects(self, container: &ContainerInspectResponse) -> bool { self.retained.zip(container.id.as_ref()).is_some_and(|(ids, id)| ids.contains(id)) }

    pub(crate) fn declared(project: &Project, container: &ContainerInspectResponse) -> Option<Id<{ Kind::Container }>> {
        let labels = container.config.as_ref().and_then(|config| config.labels.as_ref());
        let owned =
            project.owns(labels) && labelled(labels, Label::Session).is_none() && [WorkloadLabel::Application, WorkloadLabel::Ingress].into_iter().all(|label| labelled(labels, label).is_none());
        labelled(labels, Label::Name).filter(|_| owned)?.parse().ok()
    }

    pub(crate) async fn completed(self, (docker, project): (&Docker, &Project), observed: &Observation, desired: &BTreeSet<&Id<{ Kind::Container }>>) -> Result<(), DeploymentError> {
        let retained = observed.containers.iter().filter(|held| self.protects(held)).filter_map(|held| Some((held.id.as_ref()?, Self::declared(project, held)?)));
        let (standing, obsolete): (Vec<_>, Vec<_>) = retained.partition(|(_, owned)| desired.contains(owned));
        for (id, _) in obsolete {
            docker.remove_owned(project, id).await?;
        }
        let routed = self.routed.iter().filter(|id| desired.contains(id)).cloned();
        let names = routed.chain(standing.into_iter().map(|(_, owned)| owned)).filter(|_| !observed.replacing(project).is_empty()).collect::<BTreeSet<_>>();
        for id in names {
            docker.settle(project, &project.container_name(id.name()), Handover::Complete).await?;
        }
        Ok(())
    }
}

struct Upstreams<'route> {
    route: &'route AddressedRoute,
    endpoints: NEBTreeSet<SocketAddr>,
    sources: Vec<(SocketAddr, BackendLocation)>,
}

pub(crate) struct Ingress<'deployment> {
    pub gateway: Gateway<'deployment>,
    pub observed: &'deployment Observation,
    pub environment: &'deployment Environment,
    pub placement: &'deployment Placement,
    pub proxy: OnceCell<(String, LoadedConfiguration)>,
    pub tunnels: Mutex<BTreeMap<Domain, edge::Entrance>>,
    pub bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn unreachable(environment: &Environment, placement: &Placement) -> Vec<(Subject, DeploymentError)> {
    let owner = placement.ingress.as_ref().filter(|owner| environment.machines.iter().any(|machine| machine.id == **owner));
    let refused = |route: &AddressedRoute| {
        let reachable = |machine: &Id<{ Kind::Machine }>| owner.is_some_and(|owner| machine == owner || placement.path(owner, machine).is_some());
        let placed = match &route.route.target {
            Target::Identity => return Some((Subject::from(&environment.id), refused(environment.id.name(), "identity service routes require a deployed directory"))),
            Target::Declared(address) if address.kind() == Kind::Container =>
                placement.resources.containers.iter().find(|container| Address::from(&container.id) == *address).is_some_and(|container| reachable(&container.on)),
            Target::Declared(address) => placement.processes.iter().find(|run| Address::from(&run.process) == *address).is_some_and(|run| run.on.iter().all(|(machine, _)| reachable(machine))),
        };
        let subject = if let Target::Declared(address) = &route.route.target { address.segments().first().cloned() } else { None };
        let reason =
            owner.map_or_else(|| "no ingress gateway has been assigned".to_owned(), |_| format!("no durable private network from the ingress machine to all backends of {}", route.address.fqdn));
        (!placed).then_some((Address::from(subject?).into(), refused(owner.map_or_else(|| environment.id.name(), Id::name), reason)))
    };
    placement.routes.iter().filter_map(refused).collect()
}

pub(crate) fn routed(placement: &Placement) -> BTreeMap<Address, Vec<&AddressedRoute>> {
    grouped(placement.routes.iter().filter_map(|route| match &route.route.target {
        Target::Declared(address) => Some((address.segments().first().cloned()?.into(), [route])),
        Target::Identity => None,
    }))
}

pub(crate) fn origin(paths: &Paths<'_>, machine: &Id<{ Kind::Machine }>) -> Result<Option<IpAddr>, DeploymentError> {
    let gateway = paths.placement.ingress.as_ref().filter(|gateway| *gateway != machine);
    let is_routed = |address: Address| paths.placement.routes.iter().any(|route| matches!(&route.route.target, Target::Declared(held) if *held == address));
    let mut containers = paths.placement.resources.containers.iter().filter(|container| container.on == *machine).map(|container| Address::from(&container.id));
    let serves = containers.any(is_routed) || paths.placement.runs_on(machine).any(|(run, _)| is_routed(Address::from(&run.process)));
    Ok(gateway.filter(|_| serves).map(|gateway| paths.between(gateway, machine)).transpose()?.map(|addresses| *addresses.first()))
}

pub(crate) fn owner(environment: &Environment, placement: &Placement, state: &Snapshot) -> Result<Option<Id<{ Kind::Machine }>>, DeploymentError> {
    let held = state.journal().iter().rev().find_map(|(id, _)| if let OperationTarget::Ingress { machine, .. } = &id.target { Some(machine) } else { None });
    match (placement.ingress.as_ref(), held) {
        (Some(assigned), Some(held)) if assigned != held =>
            Err(refused(assigned.name(), format!("ingress is owned by {}; its listener and certificate state must move before changing the owner", held.name()))),
        (None, _) if !placement.routes.is_empty() => Err(refused(environment.id.name(), "no ingress gateway has been assigned")),
        (assigned, held) => Ok(assigned.or(held).cloned()),
    }
}

// --- [RECONCILIATION]

impl<'deployment> Ingress<'deployment> {
    fn destinations(&self) -> Result<BTreeMap<&'deployment Domain, (&'deployment DnsZone, Option<&'deployment Edge>)>, DeploymentError> {
        let owner = self.gateway.owner.name();
        let public = self.placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public).map(|stated| {
            let zone = stated.route.zone.as_ref().or(self.environment.zone.as_ref()).filter(|zone| *zone.id() == stated.address.zone);
            let zone = zone.ok_or_else(|| refused(owner, format!("the DNS authority for {} is absent from the declaration", stated.address.fqdn)))?;
            Ok::<_, DeploymentError>((&stated.address.fqdn, [(zone, stated.route.edge.as_ref())]))
        });
        grouped::<_, _, Vec<_>>(public.collect::<Result<Vec<_>, _>>()?)
            .into_iter()
            .map(|(host, values)| values.into_iter().all_equal_value().map(|target| (host, target)).map_err(|_| refused(owner, format!("{host} has conflicting DNS or edge destinations"))))
            .collect()
    }

    fn direct(&self) -> Result<impl Iterator<Item = &'deployment Domain>, DeploymentError> { Ok(self.destinations()?.into_iter().filter(|(_, (_, edge))| edge.is_none()).map(|(host, _)| host)) }

    fn certificates(&self) -> Option<&'deployment Acme> { self.environment.ingress.as_ref()?.certificates.as_ref() }

    fn addresses(&self, connected: &str) -> Result<Vec<IpAddr>, DeploymentError> {
        match self.environment.ingress.as_ref().map(|ingress| ingress.addresses.as_slice()) {
            Some(addresses @ [_, ..]) => Ok(addresses.to_vec()),
            Some([]) | None => Ok(vec![connected.parse().map_err(|_| refused(self.gateway.owner.name(), "public routes need a declared ingress address when SSH uses a name"))?]),
        }
    }

    pub(crate) fn private(&self, paths: &Paths<'_>) -> Result<BTreeSet<IpAddr>, DeploymentError> {
        let subnets = self.environment.subnets_for(self.gateway.owner).map(|(_, subnet)| subnet.cidr).collect::<Vec<_>>();
        if subnets.is_empty() { Ok(BTreeSet::new()) } else { Ok(paths.active(self.gateway.owner)?.filter(|address| subnets.iter().any(|subnet| subnet.contains(address))).collect()) }
    }

    pub(crate) async fn open(&self, private: &BTreeSet<IpAddr>, connected: &str) -> Result<(), DeploymentError> {
        let is_direct = self.direct()?.next().is_some();
        let public = if is_direct { self.addresses(connected)? } else { Vec::new() };
        let opened = self.gateway.listening(self.observed, (&public, private), self.certificates().filter(|_| is_direct)).await?;
        drop(self.proxy.set(opened));
        Ok(())
    }

    pub(crate) async fn connect(&self, tunnel: &Address, held: &Recorded, accounts: &Accounts, within: Duration) -> Result<(), DeploymentError> {
        let tunnelled = self.destinations()?.into_iter().filter_map(|(host, (zone, edge))| Some((host, zone, edge?))).filter(|(_, zone, _)| edge::tunnel_of(zone) == *tunnel).collect::<Vec<_>>();
        let connected = edge::connected((&self.gateway, self.observed), &tunnelled, accounts, held, within).await?;
        self.tunnels.lock().unwrap_or_else(PoisonError::into_inner).extend(connected);
        Ok(())
    }

    pub(crate) async fn publish(
        &self,
        (owner, routes): (&Address, &[&'deployment AddressedRoute]),
        engines: impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        backends: &[(Name, Backend)],
        (claim, revision): (&Claim, Revision),
    ) -> Result<(), DeploymentError> {
        let upstreams = stream::iter(routes).map(async |route| self.upstream(route, &engines, backends).await).buffered(self.bound.get()).try_collect::<Vec<_>>().await?;
        let direct = self.direct()?.collect::<BTreeSet<_>>();
        let certificates = self.certificates().filter(|_| !direct.is_empty());
        let hosts = routes.iter().filter(|route| route.route.visibility == Visibility::Public).map(|route| &route.address.fqdn).collect::<BTreeSet<_>>();
        let release = Release {
            configuration: configured(&upstreams, certificates)?,
            backends: backend_locations(self.gateway.owner.name(), upstreams.iter().flat_map(|upstream| &upstream.sources))?,
            names: hosts.iter().filter(|host| certificates.is_some() && direct.contains(**host)).map(|&host| host.clone()).collect(),
            domains: hosts.into_iter().cloned().collect(),
        };
        let drain_for = routes.iter().filter_map(|route| self.drains(route)).max().unwrap_or_default();
        let (proxy, loaded) = self.opened()?;
        self.gateway.switch(proxy, (owner, release), Expected::Loaded(loaded), (claim, revision), (drain_for, self.bound)).await
    }

    pub(crate) async fn withdraw(&self, owner: &Address, (claim, revision): (&Claim, Revision)) -> Result<(), DeploymentError> {
        let (proxy, loaded) = self.opened()?;
        self.gateway.switch(proxy, (owner, Release::default()), Expected::Loaded(loaded), (claim, revision), (LEAVES_WITHIN, self.bound)).await?;
        self.gateway.commit(owner, (claim, revision)).await
    }

    pub(crate) async fn announce(
        &self,
        host: &Domain,
        connected: &str,
        accounts: &Accounts,
        (step, state): (&mut Step<'_, Address, DeploymentError>, &Snapshot),
        within: Duration,
    ) -> Result<Outputs, DeploymentError> {
        let Gateway { project, owner, .. } = self.gateway;
        let Some((zone, edge)) = self.destinations()?.remove(host) else { return Ok(Outputs::default()) };
        if edge.is_some() {
            let entrance = self.tunnels.lock().unwrap_or_else(PoisonError::into_inner).get(host).cloned();
            let entrance = entrance.ok_or_else(|| refused(owner.name(), format!("the tunnel of {host} is not connected")))?;
            entrance.cache(host, ownership::owner(project)).await?;
            return dns::publish((project, owner), (host, zone), dns::Destination::Records(vec![entrance.record(host)?]), accounts, (step, state), within).await;
        }
        let (origins, ttl) = (self.addresses(connected)?, self.environment.ingress.as_ref().and_then(|entry| entry.ttl));
        let published = dns::publish((project, owner), (host, zone), dns::Destination::Direct { origins: &origins, ttl }, accounts, (step, state), within).await?;
        if self.certificates().is_some() {
            let held = serving(self.gateway.docker, &self.opened()?.0).certificates(&BTreeSet::from([host.to_string()]), within).await?;
            held.map(drop).ok_or_else(|| refused(owner.name(), format!("the proxy holds no certificate for {host} yet")))?;
        }
        Ok(published)
    }

    fn opened(&self) -> Result<&(String, LoadedConfiguration), DeploymentError> { self.proxy.get().ok_or_else(|| refused(self.gateway.owner.name(), "the ingress proxy is not running")) }

    fn drains(&self, route: &AddressedRoute) -> Option<Duration> {
        let Target::Declared(address) = &route.route.target else { return None };
        let process = self.placement.processes.iter().find(|run| Address::from(&run.process) == *address).map(|run| run.keep.stop.within);
        let container = || self.placement.resources.containers.iter().find(|container| Address::from(&container.id) == *address).map(|container| container.keep.stop.within);
        process.or_else(container).map(Duration::from)
    }

    async fn upstream(
        &self,
        route: &'deployment AddressedRoute,
        engines: &impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        backends: &[(Name, Backend)],
    ) -> Result<Upstreams<'deployment>, DeploymentError> {
        let owner = self.gateway.owner.name();
        let sources = match &route.route.target {
            Target::Declared(address) if address.kind() == Kind::Container => {
                let container = self.placement.resources.containers.iter().find(|container| Address::from(&container.id) == *address);
                let container = container.ok_or_else(|| refused(owner, format!("{address} has no deployment assignment")))?;
                let machine = container.on.name();
                let port = container.port.ok_or_else(|| refused(machine, format!("{address} has no ingress port")))?;
                vec![self.gateway.endpoint(engines(machine)?, machine, &self.gateway.project.container_name(container.id.name()), port).await?]
            }
            Target::Declared(address) =>
                stream::iter(backends.iter().filter(|(_, backend)| Address::from(&backend.process) == *address))
                    .map(async |(machine, backend)| self.gateway.endpoint(engines(machine)?, machine, &backend.id, backend.port).await)
                    .buffer_unordered(self.bound.get())
                    .try_collect()
                    .await?,
            Target::Identity => return Err(refused(owner, "identity service routes require a deployed directory")),
        };
        let endpoints = NEBTreeSet::try_from_set(sources.iter().map(|(address, _)| *address).collect()).ok_or_else(|| refused(owner, format!("{} has no ready backend", route.address.fqdn)))?;
        Ok(Upstreams { route, endpoints, sources })
    }
}

fn configured(upstreams: &[Upstreams<'_>], certificates: Option<&Acme>) -> Result<Routes, DeploymentError> {
    let routes = upstreams.iter().map(|Upstreams { route: AddressedRoute { route, address }, endpoints, .. }| {
        let listener = match (route.visibility, route.edge.as_ref(), certificates) {
            (Visibility::Private, _, _) => Listener::Http { entry_point: Entry::Private.into() },
            (Visibility::Public, Some(_), _) => Listener::Http { entry_point: Entry::Edge.into() },
            (Visibility::Public, None, None) => Listener::Http { entry_point: Entry::Public.into() },
            (Visibility::Public, None, Some(_)) => Listener::Https { entry_point: Entry::Tls.into(), resolver: RESOLVER },
        };
        Route { host: address.fqdn.as_ref(), path: route.path.as_ref().map(AsRef::as_ref), listener, backends: endpoints, response_timeout: route.timeout.map(Duration::from) }
    });
    Ok(Routes::new(routes)?)
}

// --- [OBSERVATION]

pub(crate) async fn active_public(docker: &Docker, project: &Project, host: &Domain) -> Result<bool, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(false) };
    let active = serving(docker, &proxy).loaded().await?;
    Ok([Entry::Public, Entry::Tls, Entry::Edge].into_iter().any(|entry| active.routes_host(entry.into(), host.as_ref())))
}

fn observation_deadline(duration: Duration) -> io::Result<Instant> {
    Instant::now().checked_add(duration).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ingress deadline exceeds the host clock range"))
}

async fn observe_until<T>(deadline: Instant, observe: impl AsyncFn() -> Result<Option<T>, DeploymentError>) -> Result<T, DeploymentError> {
    let late = || io::Error::new(io::ErrorKind::TimedOut, "ingress did not converge before the deadline").into();
    let attempt = async || timeout_at(deadline, observe()).await.unwrap_or(Ok(None))?.ok_or_else(late);
    attempt.retry(ConstantBuilder::default().without_max_times()).adjust(|_, wait| wait.filter(|wait| Instant::now() + *wait < deadline)).await
}

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }
