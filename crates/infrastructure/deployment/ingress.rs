use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use backon::{BackoffBuilder, ConstantBuilder};
use bollard::models::ContainerInspectResponse;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use tokio::time::{Instant, sleep, timeout_at};
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::{Domain, Name};
use zirbana::network::Vpc;
use zirbana::project::Document;
use zirbana::provider::DnsZone;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana::route::{Acme, Edge, Target, Visibility};
use zirbana_docker::{Daemon, Docker, Label, Project};
use zirbana_placement::placement::{AddressedRoute, Placement};
use zirbana_reverse_proxy::traefik::Routes;
use zirbana_reverse_proxy::{Listener, Route};
use zirbana_state::environment::Claim;
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget, Revision};

use self::gateway::{Entry, Gateway, RESOLVER, retained_proxy};
use self::publication::{BackendLocation, Release, backend_locations};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::network::connectivity::Paths;
use crate::ownership::{WorkloadLabel, labelled};
use crate::record::Deployed;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dns;
pub(crate) mod edge;
mod gateway;
mod publication;
mod repair;
mod rollback;

pub(crate) use gateway::observed;
pub(crate) use publication::{detach, live_backends, occupied, recreated, retained_backends};
pub(crate) use repair::repair;
pub(crate) use rollback::{rollback, rollback_machines, rollback_source};

// --- [TYPES] ---------------------------------------------------------------------------

type Engines = BTreeMap<Name, (zirbana_ssh::Client, Docker, Daemon)>;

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

    pub(crate) async fn completed(self, docker: &Docker, project: &Project, desired: &BTreeSet<&Id<{ Kind::Container }>>) -> Result<(), DeploymentError> {
        let mut names = self.routed.iter().filter(|id| desired.contains(id)).cloned().collect::<BTreeSet<_>>();
        for id in self.retained.into_iter().flatten() {
            let Some(container) = docker.container(id).await? else { continue };
            let Some(owned) = Self::declared(project, &container) else { continue };
            if desired.contains(&owned) {
                names.insert(owned);
            } else {
                docker.remove_owned_container(project, id).await?;
            }
        }
        for id in names {
            docker.complete_handover(project, &project.container_name(id.name())).await?;
        }
        Ok(())
    }
}

struct Upstreams<'route> {
    route: &'route AddressedRoute,
    endpoints: NEBTreeSet<SocketAddr>,
    sources: Vec<(SocketAddr, BackendLocation)>,
}

struct Ingress<'deployment> {
    gateway: Gateway<'deployment>,
    environment: &'deployment Environment,
    placement: &'deployment Placement,
    engines: &'deployment Engines,
    origins: &'deployment BTreeMap<Name, IpAddr>,
    bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn public_ports(environment: &Environment, network: &Vpc) -> BTreeSet<u16> {
    let serves = environment.routes.iter().any(|route| route.visibility == Visibility::Public && route.edge.is_none());
    let ingress = environment.ingress.as_ref().filter(|ingress| serves && network.subnets.iter().any(|subnet| subnet.machines.contains(&ingress.machine)));
    ingress.into_iter().flat_map(|ingress| [Some(Entry::Public), ingress.certificates.as_ref().map(|_| Entry::Tls)]).flatten().map(Entry::port).collect()
}

pub(crate) fn preflight(environment: &Environment, placement: &Placement) -> Result<(), DeploymentError> {
    let Some(owner) = placement.ingress.as_ref() else {
        return placement.routes.is_empty().then_some(()).ok_or_else(|| refused(environment.id.name(), "no ingress gateway has been assigned"));
    };
    environment.machines.iter().any(|machine| machine.id == *owner).ok_or_else(|| refused(owner.name(), "the ingress machine is absent from the environment"))?;
    let reachable = |machine: &Id<{ Kind::Machine }>| machine == owner || placement.path(owner, machine).is_some();
    placement.routes.iter().try_for_each(|route| {
        let placed = match &route.route.target {
            Target::Process(reference) => placement.processes.iter().find(|run| run.process == *reference).is_some_and(|run| run.on.iter().all(|(machine, _)| reachable(machine))),
            Target::Container(id) => placement.resources.containers.iter().find(|container| container.id == *id).is_some_and(|container| reachable(&container.on)),
            Target::Identity => return Err(refused(owner.name(), "identity service routes require a deployed directory")),
        };
        placed.ok_or_else(|| refused(owner.name(), format!("no durable private network from the ingress machine to all backends of {}", route.address.zone.domain)))
    })
}

pub(crate) fn origins(paths: &Paths<'_>) -> Result<BTreeMap<Name, IpAddr>, DeploymentError> {
    let placement = paths.placement;
    let Some(gateway) = placement.ingress.as_ref() else { return Ok(BTreeMap::new()) };
    let routed = |target: &Target| placement.routes.iter().any(|route| route.route.target == *target);
    let processes = placement.processes.iter().filter(|run| routed(&Target::Process(run.process.clone()))).flat_map(|run| run.on.iter().map(|(machine, _)| machine));
    let containers = placement.resources.containers.iter().filter(|container| routed(&Target::Container(container.id.clone()))).map(|container| &container.on);
    processes.chain(containers).filter(|machine| *machine != gateway).unique().map(|machine| Ok((machine.name().clone(), *paths.between(gateway, machine)?.first()))).collect()
}

// --- [RECONCILIATION]

pub(crate) async fn reconcile(
    (document, project): (&Document, &Project),
    (paths, origins): (&Paths<'_>, &BTreeMap<Name, IpAddr>),
    engines: &Engines,
    assigned: &BTreeMap<Name, Vec<Backend>>,
    (claim, revision): (&mut Claim<'_, Deployed>, Revision),
    accounts: &Accounts,
    bound: NonZero<usize>,
) -> Result<(), DeploymentError> {
    let (environment, placement) = (paths.environment, paths.placement);
    let Some(owner) = owner(environment, placement, claim)? else { return Ok(()) };
    let (connection, docker, daemon) = engines.get(owner.name()).ok_or_else(|| refused(owner.name(), "the ingress machine has no running Docker engine"))?;
    let within = document.timeout.map_or_else(|| Duration::from(Ready::within()), Duration::from);
    if placement.routes.is_empty() {
        return detach(project, docker, &owner, claim, revision, within).await;
    }
    let serving = Ingress { gateway: Gateway::new(docker, project, &owner), environment, placement, engines, origins, bound };
    let gateway = &serving.gateway;
    let upstreams = serving.upstreams(assigned).await?;
    let (direct, tunnels): (Vec<_>, Vec<_>) =
        serving.destinations()?.into_iter().partition_map(|(host, (zone, edge))| edge.map_or(Either::Left((host, zone)), |edge| Either::Right((host, zone, edge))));
    let certificates = environment.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref()).filter(|_| !direct.is_empty());
    let public = match environment.ingress.as_ref().map(|ingress| ingress.addresses.as_slice()) {
        _ if direct.is_empty() => Vec::new(),
        Some(addresses @ [_, ..]) => addresses.to_vec(),
        Some([]) | None => vec![connection.host().parse().map_err(|_| refused(owner.name(), "public routes need a declared ingress address when SSH uses a name"))?],
    };
    let subnets = environment.subnets_for(&owner).map(|(_, subnet)| subnet.cidr).collect::<Vec<_>>();
    let private = if subnets.is_empty() { BTreeSet::new() } else { paths.active(&owner)?.filter(|address| subnets.iter().any(|subnet| subnet.contains(address))).collect() };
    let release = Release {
        configuration: routes(&upstreams, certificates)?.render()?,
        backends: backend_locations(owner.name(), upstreams.iter().flat_map(|upstream| &upstream.sources))?,
        names: certificates.into_iter().flat_map(|_| direct.iter().map(|(host, _)| (*host).clone())).collect(),
        domains: direct.iter().map(|(host, _)| *host).chain(tunnels.iter().map(|(host, _, _)| *host)).cloned().collect(),
    };
    let id = OperationId { revision, target: OperationTarget::Ingress(owner.clone()), action: OperationAction::Publish };
    gateway.resume_drain(claim, revision).await?;
    claim.intend(&id, Timestamp::now(), Some(owner.clone())).await?;
    let deadline = observation_deadline(within)?;
    let publish_direct = async |writer: &mut Claim<'_, Deployed>| {
        for &(host, zone) in &direct {
            let target = dns::Destination::Direct { origins: &public, ttl: environment.ingress.as_ref().and_then(|entry| entry.ttl) };
            dns::published((project, &owner), (host, zone), target, writer, revision, accounts, deadline.saturating_duration_since(Instant::now())).await?;
        }
        Ok::<_, DeploymentError>(())
    };
    let published = async {
        if certificates.is_some() {
            Box::pin(publish_direct(claim)).await?;
        }
        let proxy = gateway.container(daemon, (&public, &private), certificates).await?;
        let publish = async |writer: &mut Claim<'_, Deployed>, expires: Instant| {
            if certificates.is_none() {
                Box::pin(publish_direct(writer)).await?;
            }
            edge::published(gateway, daemon, &tunnels, (writer, revision), accounts, expires).await
        };
        gateway.switch(proxy, release, None, (claim, id.clone()), (deadline, within, bound), publish).await
    }
    .await;
    match published {
        Ok(()) => Ok(docker.complete_handover(project, &gateway.name).await?),
        Err(error) if claim.state().journal().get(&id).is_some_and(|operation| operation.receipts().is_empty()) => {
            let restored = Box::pin(docker.roll_back_handover(project, &gateway.name)).await.map_err(DeploymentError::from);
            DeploymentError::cleaned(Err(error), restored)
        }
        Err(error) => Err(error),
    }
}

fn owner(environment: &Environment, placement: &Placement, claim: &Claim<'_, Deployed>) -> Result<Option<Id<{ Kind::Machine }>>, DeploymentError> {
    let held = claim.state().journal().iter().filter_map(|(id, operation)| match &id.target {
        OperationTarget::Ingress(machine) => Some((operation.sequence(), machine)),
        _ => None,
    });
    let held = held.max_by_key(|(key, _)| *key).map(|(_, machine)| machine);
    match (placement.ingress.as_ref(), held) {
        (Some(assigned), Some(held)) if assigned != held =>
            Err(refused(assigned.name(), format!("ingress is owned by {}; its listener and certificate state must move before changing the owner", held.name()))),
        (None, _) if !placement.routes.is_empty() => Err(refused(environment.id.name(), "no ingress gateway has been assigned")),
        (None, None) => Ok(None),
        (assigned, held) => Ok(assigned.or(held).cloned()),
    }
}

impl<'deployment> Ingress<'deployment> {
    fn engine(&self, machine: &Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError> {
        let is_owner = machine == self.gateway.owner.name();
        let origin = self.origins.get(machine).copied().filter(|_| !is_owner);
        let engine = self.engines.get(machine).filter(|_| is_owner || origin.is_some());
        engine.map(|(_, engine, _)| (engine, origin)).ok_or_else(|| refused(machine, "the backend has no private route to the ingress gateway"))
    }

    async fn upstreams(&self, assigned: &BTreeMap<Name, Vec<Backend>>) -> Result<Vec<Upstreams<'deployment>>, DeploymentError> {
        stream::iter(&self.placement.routes).map(async |route| self.upstream(route, assigned).await).buffered(self.bound.get()).try_collect().await
    }

    async fn upstream(&self, route: &'deployment AddressedRoute, assigned: &BTreeMap<Name, Vec<Backend>>) -> Result<Upstreams<'deployment>, DeploymentError> {
        let owner = self.gateway.owner.name();
        let sources = match &route.route.target {
            Target::Process(reference) => {
                let candidates = assigned.iter().flat_map(|(machine, backends)| backends.iter().filter(|backend| backend.process == *reference).map(move |backend| (machine, backend)));
                stream::iter(candidates)
                    .map(async |(machine, backend)| self.gateway.endpoint(self.engine(machine)?, machine, &backend.id, backend.port).await)
                    .buffer_unordered(self.bound.get())
                    .try_collect()
                    .await?
            }
            Target::Container(id) => {
                let container = self.placement.resources.containers.iter().find(|container| container.id == *id).ok_or_else(|| refused(owner, format!("{id} has no deployment assignment")))?;
                let machine = container.on.name();
                let port = container.port.ok_or_else(|| refused(machine, format!("{id} has no ingress port")))?;
                vec![self.gateway.endpoint(self.engine(machine)?, machine, &self.gateway.project.container_name(id.name()), port).await?]
            }
            Target::Identity => return Err(refused(owner, "identity service routes require a deployed directory")),
        };
        let endpoints = NEBTreeSet::try_from_set(sources.iter().map(|(address, _)| *address).collect()).ok_or_else(|| refused(owner, format!("{} has no ready backend", route.address.fqdn)))?;
        Ok(Upstreams { route, endpoints, sources })
    }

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
}

fn routes(upstreams: &[Upstreams<'_>], certificates: Option<&Acme>) -> Result<Routes, DeploymentError> {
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
    let active = observed(docker, &proxy).await?;
    Ok([Entry::Public, Entry::Tls, Entry::Edge].into_iter().any(|entry| active.routes_host(entry.into(), host.as_ref())))
}

fn observation_deadline(duration: Duration) -> io::Result<Instant> {
    Instant::now().checked_add(duration).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ingress deadline exceeds the host clock range"))
}

async fn observe_until<T>(deadline: Instant, observe: impl AsyncFn() -> Result<Option<T>, DeploymentError>) -> Result<T, DeploymentError> {
    let mut pauses = ConstantBuilder::default().without_max_times().build();
    let mut failure = None;
    loop {
        if Instant::now() >= deadline {
            break Err(failure.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "ingress did not converge before the deadline").into()));
        }
        match timeout_at(deadline, observe()).await {
            Ok(Ok(Some(value))) => break Ok(value),
            Ok(Ok(None)) => failure = None,
            Ok(Err(error)) => failure = Some(error),
            Err(timeout) => break Err(failure.unwrap_or_else(|| io::Error::from(timeout).into())),
        }
        sleep(pauses.next().unwrap_or_default().min(deadline.saturating_duration_since(Instant::now()))).await;
    }
}

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }
