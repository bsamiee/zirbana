use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerInspectResponse;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use tokio::sync::{Mutex, OnceCell};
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
use zirbana_reverse_proxy::traefik::proxy::Switch;
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::{Listener, Route};

use self::gateway::{Entry, RESOLVER, retained_proxy, serving};
use self::publication::handed_over;
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::network::connectivity::Paths;
use crate::ownership::{self, WorkloadLabel, labelled};
use crate::state::Snapshot;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dns;
pub(crate) mod edge;
mod gateway;
mod publication;

pub(crate) use gateway::{Gateway, ProxyContainer, account, close};
pub(crate) use publication::{Publication, Published, ROUTES, detach, file, live_backends, occupied, publications, retained_backends};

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

struct Upstreams<'route> {
    route: &'route AddressedRoute,
    endpoints: NEBTreeSet<SocketAddr>,
    containers: Vec<(Name, String)>,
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
        let is_other = labelled(labels, Label::Session).is_some() || [WorkloadLabel::Application, WorkloadLabel::Ingress].into_iter().any(|label| labelled(labels, label).is_some());
        labelled(labels, Label::Name).filter(|_| project.owns(labels) && !is_other)?.parse().ok()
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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn routed(placement: &Placement) -> BTreeMap<Address, Vec<&AddressedRoute>> {
    grouped(placement.routes.iter().filter_map(|route| match &route.route.target {
        Target::Declared(address) => Some((address.segments().first().cloned()?.into(), [route])),
        Target::Identity => None,
    }))
}

pub(crate) fn unreachable(environment: &Environment, placement: &Placement) -> Vec<(Subject, DeploymentError)> {
    let owner = placement.ingress.as_ref().filter(|owner| environment.machines.iter().any(|machine| machine.id == **owner));
    let is_reachable = |machine: &Id<{ Kind::Machine }>| owner.is_some_and(|owner| machine == owner || placement.path(owner, machine).is_some());
    let refused_route = |route: &AddressedRoute| {
        let Target::Declared(address) = &route.route.target else {
            return Some((Subject::from(&environment.id), refused(environment.id.name(), "identity service routes require a deployed directory")));
        };
        let container = placement.resources.containers.iter().find(|container| Address::from(&container.id) == *address).map(|container| is_reachable(&container.on));
        let process = || placement.processes.iter().find(|run| Address::from(&run.process) == *address).map(|run| run.on.keys().into_iter().all(is_reachable));
        let is_placed = container.or_else(process).unwrap_or_default();
        let (target, reason) = match owner {
            None => (environment.id.name(), "no ingress gateway has been assigned".to_owned()),
            Some(owner) => (owner.name(), format!("no durable private network from the ingress machine to all backends of {}", route.address.fqdn)),
        };
        (!is_placed).then_some((Address::from(address.segments().first().cloned()?).into(), refused(target, reason)))
    };
    placement.routes.iter().filter_map(refused_route).collect()
}

pub(crate) fn origin(paths: &Paths<'_>, machine: &Id<{ Kind::Machine }>) -> Result<Option<IpAddr>, DeploymentError> {
    let gateway = paths.placement.ingress.as_ref().filter(|gateway| *gateway != machine);
    let is_routed = |address: Address| paths.placement.routes.iter().any(|route| matches!(&route.route.target, Target::Declared(held) if *held == address));
    let containers = paths.placement.resources.containers.iter().filter(|container| container.on == *machine).map(|container| Address::from(&container.id));
    let serves = containers.chain(paths.placement.runs_on(machine).map(|(run, _)| Address::from(&run.process))).any(is_routed);
    Ok(gateway.filter(|_| serves).map(|gateway| paths.between(gateway, machine)).transpose()?.map(|addresses| *addresses.first()))
}

pub(crate) fn owner(environment: &Environment, placement: &Placement, state: &Snapshot) -> Result<Option<Id<{ Kind::Machine }>>, DeploymentError> {
    match &placement.ingress {
        None if !placement.routes.is_empty() => Err(refused(environment.id.name(), "no ingress gateway has been assigned")),
        None => Ok(publications(state)?.into_iter().find(|(_, held)| !held.is_empty()).map(|(_, held)| held.gateway)),
        assigned => Ok(assigned.clone()),
    }
}

// --- [ENTRANCE]

impl<'deployment> Ingress<'deployment> {
    fn destinations(&self) -> Result<BTreeMap<&'deployment Domain, (&'deployment DnsZone, Option<&'deployment Edge>)>, DeploymentError> {
        let owner = self.gateway.owner.name();
        let public = self.placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public).map(|stated| {
            let zone = stated.route.zone.as_ref().or(self.environment.zone.as_ref()).filter(|zone| *zone.id() == stated.address.zone);
            let zone = zone.ok_or_else(|| refused(owner, format!("the DNS authority for {} is absent from the declaration", stated.address.fqdn)))?;
            Ok::<_, DeploymentError>((&stated.address.fqdn, [(zone, stated.route.edge.as_ref())]))
        });
        let agreed = grouped::<_, _, Vec<_>>(public.collect::<Result<Vec<_>, _>>()?).into_iter().map(|(host, stated)| {
            let destination = stated.into_iter().all_equal_value().map_err(|_| refused(owner, format!("{host} has conflicting DNS or edge destinations")))?;
            Ok((host, destination))
        });
        agreed.collect()
    }

    fn direct(&self) -> Result<BTreeSet<&'deployment Domain>, DeploymentError> { Ok(self.destinations()?.into_iter().filter(|(_, (_, edge))| edge.is_none()).map(|(host, _)| host).collect()) }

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

    pub(crate) async fn open(&self, private: &BTreeSet<IpAddr>, connected: &str, account: Option<&[u8]>) -> Result<(), DeploymentError> {
        let is_direct = !self.direct()?.is_empty();
        let public = if is_direct { self.addresses(connected)? } else { Vec::new() };
        drop(self.proxy.set(self.gateway.listening(self.observed, (&public, private), self.certificates().filter(|_| is_direct), account).await?));
        Ok(())
    }

    fn opened(&self) -> Result<&(String, LoadedConfiguration), DeploymentError> { self.proxy.get().ok_or_else(|| refused(self.gateway.owner.name(), "the ingress proxy is not running")) }

    pub(crate) async fn connect(&self, tunnel: &Address, held: &Recorded, accounts: &Accounts, within: Duration) -> Result<(), DeploymentError> {
        let tunnelled = self.destinations()?.into_iter().filter_map(|(host, (zone, edge))| Some((host, zone, edge?))).filter(|(_, zone, _)| edge::tunnel_of(zone) == *tunnel).collect::<Vec<_>>();
        self.tunnels.lock().await.extend(edge::connected(&self.gateway, self.observed, &tunnelled, accounts, held, within).await?);
        Ok(())
    }

    // --- [ROUTES]

    pub(crate) async fn publish(
        &self,
        file: &str,
        routes: &[&'deployment AddressedRoute],
        engines: impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        backends: &[(Name, Backend)],
        Published { standing, open }: Published,
        record: impl AsyncFnOnce(&Publication) -> Result<(), DeploymentError>,
    ) -> Result<Publication, DeploymentError> {
        let upstreams = stream::iter(routes).map(async |route| self.upstream(route, &engines, backends).await).buffered(self.bound.get()).try_collect::<Vec<_>>().await?;
        let configured = configured(&upstreams, self.certificates().filter(|_| self.direct().is_ok_and(|direct| !direct.is_empty())))?;
        let serves = grouped(upstreams.into_iter().flat_map(|upstream| upstream.containers).map(|(machine, id)| (machine, [id])));
        let ((proxy, loaded), owner) = (self.opened()?, self.gateway.owner);
        let serving = serving(self.gateway.docker, proxy);
        let installed = serving.installed(file).await?.unwrap_or_default();
        let is_wanted = |held: &Publication| (&held.gateway, &held.proxy, &held.routes, &held.backends) == (owner, proxy, &configured, &serves);
        let is_served = open.is_none() && installed == configured && configured.are_loaded(loaded);
        if let Some(held) = standing.filter(|held| is_served && is_wanted(held)) {
            return Ok(held);
        }
        let publication = match open.filter(|held| held.gateway == *owner) {
            Some(held) if is_wanted(&held) && (installed == configured || installed == held.change.previous) => held,
            earlier => {
                let prepared = serving.prepare(file, &configured).await?;
                let change = Switch { previous: earlier.map_or(prepared.previous, |held| held.change.previous), ..prepared };
                let publication = Publication { gateway: owner.clone(), proxy: proxy.clone(), change, routes: configured, backends: serves };
                record(&publication).await?;
                publication
            }
        };
        let drain_for = routes.iter().filter_map(|route| self.drains(route)).max().unwrap_or(LEAVES_WITHIN);
        let switched = match self.gateway.probe(proxy, &publication.routes, self.bound).await {
            Ok(()) => handed_over(&serving, &publication.change, &publication.routes, drain_for).await,
            Err(error) => DeploymentError::cleaned(Err(error), serving.restore(&publication.change, &publication.routes, LOADS_WITHIN).await),
        };
        switched.map(|()| publication)
    }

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
        let Target::Declared(address) = &route.route.target else { return Err(refused(owner, "identity service routes require a deployed directory")) };
        let sockets = if address.kind() == Kind::Container {
            let container = self.placement.resources.containers.iter().find(|container| Address::from(&container.id) == *address);
            let container = container.ok_or_else(|| refused(owner, format!("{address} has no deployment assignment")))?;
            let port = container.port.ok_or_else(|| refused(container.on.name(), format!("{address} has no ingress port")))?;
            vec![(container.on.name(), self.gateway.project.container_name(container.id.name()), port)]
        } else {
            backends.iter().filter(|(_, backend)| Address::from(&backend.process) == *address).map(|(machine, backend)| (machine, backend.id.clone(), backend.port)).collect()
        };
        let sources = stream::iter(sockets).map(async |(machine, id, port)| self.gateway.endpoint(engines(machine)?, machine, &id, port).await);
        let (endpoints, containers): (BTreeSet<_>, Vec<_>) = sources.buffer_unordered(self.bound.get()).try_collect::<Vec<_>>().await?.into_iter().unzip();
        let endpoints = NEBTreeSet::try_from_set(endpoints).ok_or_else(|| refused(owner, format!("{} has no ready backend", route.address.fqdn)))?;
        Ok(Upstreams { route, endpoints, containers })
    }

    // --- [NAMES]

    pub(crate) async fn announce(
        &self,
        host: &Domain,
        connected: &str,
        accounts: &Accounts,
        step: &mut Step<'_, Address, DeploymentError>,
        state: &Snapshot,
        within: Duration,
    ) -> Result<Outputs, DeploymentError> {
        let Gateway { project, owner, .. } = self.gateway;
        let Some((zone, edge)) = self.destinations()?.remove(host) else { return Ok(Outputs::default()) };
        let bound = accounts.zone_client(zone).await?;
        let names = dns::Names { host, zone: &bound, gateway: owner, owner: ownership::owner(project), within };
        if edge.is_some() {
            let entrance = self.tunnels.lock().await.get(host).cloned().ok_or_else(|| refused(owner.name(), format!("the tunnel of {host} is not connected")))?;
            entrance.cache(host, names.owner).await?;
            return names.publish(vec![entrance.record(host)?], step, state).await;
        }
        let ttl = self.environment.ingress.as_ref().and_then(|entry| entry.ttl);
        let published = names.publish(names.addresses(&self.addresses(connected)?, ttl, state)?, step, state).await?;
        if self.certificates().is_none() {
            return Ok(published);
        }
        let held = serving(self.gateway.docker, &self.opened()?.0).certificates(&BTreeSet::from([host.to_string()]), within).await;
        match held.and_then(|held| held.ok_or_else(|| refused(owner.name(), format!("the proxy holds no certificate for {host} yet")))) {
            Ok(_) => Ok(published),
            Err(error) => {
                let earlier = dns::standing(state, &step.change.address)?.filter(|records| !records.is_empty());
                let returned = OptionFuture::from(earlier.map(|records| names.publish(records, step, state))).await.transpose();
                DeploymentError::cleaned(Err(error), returned.map(drop))
            }
        }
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

pub(crate) async fn active_public(docker: &Docker, project: &Project, host: &Domain) -> Result<bool, DeploymentError> {
    let Some(proxy) = retained_proxy(docker, project).await? else { return Ok(false) };
    let active = serving(docker, &proxy).loaded().await?;
    Ok([Entry::Public, Entry::Tls, Entry::Edge].into_iter().any(|entry| active.routes_host(entry.into(), host.as_ref())))
}

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }
