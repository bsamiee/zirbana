use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator};
use secrecy::SecretString;
use url::Host;
use zirbana::app::App;
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::errors::{Site, grouped};
use zirbana::hosting::ServiceKind;
use zirbana::names::{Key, Name, VariableName};
use zirbana::reference::{Address, EnvironmentAddress, Id, Kind};
use zirbana::resource::connection::Property;
use zirbana::values::View;
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::{PublishedPort, publish, requested};
use zirbana_docker::networks::SharedNetwork;
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_machine::firewall::Opening;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, interface, ports};
use zirbana_placement::connection::{Access, Binding, Bindings, DatabaseEndpoint, ServiceEndpoint, Serving};
use zirbana_placement::errors::IssuedValue;
use zirbana_placement::network::{Routes, private_address};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement};

use crate::DeploymentError;
use crate::application::container::process_name;
use crate::host::ownership;
use crate::services::serving;
use crate::state::record::Record;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Connectivity {
    links: BTreeMap<(Id<{ Kind::Machine }>, Id<{ Kind::Machine }>), NEVec<IpAddr>>,
    pub publications: BTreeMap<Id<{ Kind::Machine }>, Publications>,
}

pub(crate) struct Connections<'definition, 'record> {
    view: View<'definition>,
    bindings: Bindings<'definition, InstancePlacement>,
    stored: BTreeMap<Name, Serving<'record>>,
    hosts: BTreeMap<Name, IpAddr>,
    peers: BTreeMap<Address, (Host<String>, NonZero<u16>)>,
    proxy: Option<&'definition Name>,
    trust: Option<String>,
}

impl<'definition, 'record> Connections<'definition, 'record> {
    fn new((machine, project): (&Id<{ Kind::Machine }>, &Project), (view, placement): (View<'definition>, &'definition Placement), trust: Option<String>) -> Self {
        let instances = &placement.resources.instances;
        let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy && instance.placed.machine() == Some(machine)).map(Instance::name);
        let single = placement.runs_on(machine).filter(|(_, copies)| *copies == NonZero::<usize>::MIN);
        let network = project.network().name;
        let peers = single.filter(|_| trust.is_none()).filter_map(|(run, copies)| {
            let container = process_name(project, run.process.app.name(), &run.process.process, Some(copies));
            Some((Address::from(&run.process), (Host::Domain(format!("{container}.{network}")), run.port?)))
        });
        Self { view, bindings: Bindings::new(instances), stored: BTreeMap::new(), hosts: BTreeMap::new(), peers: peers.collect(), proxy, trust }
    }

    pub(crate) fn planned(on: (&Id<{ Kind::Machine }>, &Project), (view, placement): (View<'definition>, &'definition Placement), record: &'record Record, trust: Option<String>) -> Self {
        let mut recorded = serving(record);
        let remote = placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|machine| machine != on.0)).map(|instance| {
            let credentials = recorded.remove(instance.name()).map_or_default(|service| service.credentials);
            (instance.name().clone(), Serving { endpoint: ServiceEndpoint::Unselected, credentials })
        });
        let remote = remote.collect::<Vec<_>>();
        Self { stored: recorded.into_iter().chain(remote).collect(), ..Self::new(on, (view, placement), trust) }
    }

    pub(crate) fn access(&self) -> Access<'_> { self.trust.as_deref().map_or(Access::Private { proxy: self.proxy, hosts: &self.hosts }, |trust| Access::Host { hosts: &self.hosts, trust }) }

    pub(crate) fn app(&self, app: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> { Ok(self.bindings.connect(self.view, app, &self.stored, self.access(), &self.peers)?) }

    pub(crate) fn field(&self, app: &App, key: &Key, field: Property) -> Result<Option<SecretString>, DeploymentError> {
        Ok(self.bindings.field(self.view, app, (key, field), &self.stored, self.access(), &self.peers)?)
    }

    pub(crate) fn workload(&self, view: View<'_>, workload: &Address, property: Property) -> Result<String, DeploymentError> { Ok(self.access().workload(view, workload, property, &self.peers)?) }

    pub(crate) fn authorities(&self) -> BTreeMap<String, String> { self.access().authorities(&self.stored) }
}

pub(crate) struct Paths<'deployment> {
    pub environment: &'deployment Environment,
    pub placement: &'deployment Placement,
    pub routes: &'deployment Routes,
    pub addresses: BTreeMap<&'deployment Name, BTreeSet<IpAddr>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ConsumerPaths {
    pub local: BTreeSet<EnvironmentAddress>,
    pub private: BTreeMap<IpAddr, BTreeSet<IpNet>>,
}

impl fmt::Display for ConsumerPaths {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let local = self.local.iter().map(|consumer| format!("`{consumer}` on this machine"));
        let private = self.private.iter().map(|(address, sources)| format!("{} at {address}", sources.iter().format(", ")));
        write!(out, "{}", local.chain(private).join(", "))
    }
}

impl ConsumerPaths {
    pub(crate) fn openings(&self, published: &BTreeMap<NonZero<u16>, NonZero<u16>>) -> impl Iterator<Item = Opening> {
        let sources = self.private.iter().flat_map(|(&address, sources)| sources.iter().map(move |&source| (address, source)));
        sources.cartesian_product(published.values()).map(|((address, source), &port)| Opening { source, address, port: Some(port) })
    }
}

#[derive(Default)]
pub(crate) struct Publications {
    bindings: BTreeMap<Name, BTreeSet<IpAddr>>,
    local: BTreeMap<Name, BTreeSet<EnvironmentAddress>>,
    active: Option<BTreeSet<IpAddr>>,
}

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("{0} has no private path to {1}")]
    Missing(Id<{ Kind::Machine }>, Id<{ Kind::Machine }>),
    #[error("{0} did not report connections from its application network")]
    Unreported(Id<{ Kind::Machine }>, #[source] Box<DockerError>),
    #[error("{machine} could not reach {endpoint} from its application network: {reason}")]
    Unreached { machine: Id<{ Kind::Machine }>, endpoint: SocketAddr, reason: String },
}

// --- [PATHS]

impl Paths<'_> {
    pub(crate) fn between(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Result<NEVec<IpAddr>, PathError> {
        let addresses = self.routes.between(source, destination).iter().filter_map(|path| path.observed).unique().collect();
        NEVec::try_from_vec(addresses).ok_or_else(|| PathError::Missing(source.clone(), destination.clone()))
    }
}

// --- [CONSUMERS]

pub(crate) fn openings(placement: &Placement, machine: &Id<{ Kind::Machine }>, consumers: &BTreeMap<Name, ConsumerPaths>, record: &Record) -> impl Iterator<Item = Opening> {
    let served = placement.resources.instances.iter().filter(|instance| instance.placed.machine() == Some(machine)).map(Instance::name);
    let granted = served.filter_map(|name| Some((consumers.get(name)?, record.instances.get(name)?)));
    granted.flat_map(|(paths, stored)| paths.openings(&stored.ports).collect_vec())
}

// --- [CONNECTIONS]

impl Connectivity {
    pub(crate) fn observe(paths: &Paths<'_>, consumers: &BTreeMap<Name, ConsumerPaths>) -> Self {
        let connections = paths.placement.connections();
        let reached = connections.iter().filter_map(|(&[source, destination], instances)| Some((source, destination, instances, paths.between(source, destination).ok()?))).collect::<Vec<_>>();
        let bindings =
            reached.iter().flat_map(|(_, destination, instances, addresses)| instances.iter().map(move |&instance| (*destination, [(instance.clone(), addresses.iter().copied().collect_vec())])));
        let granted = paths.placement.resources.instances.iter().filter_map(|instance| {
            let addresses = consumers.get(instance.name())?.private.keys().copied().collect_vec();
            Some((instance.placed.machine()?, [(instance.name().clone(), addresses)]))
        });
        let mut bindings = grouped::<_, _, Vec<_>>(bindings.chain(granted));
        let publications = paths.environment.machines.iter().map(|machine| {
            let bindings = grouped(bindings.remove(&machine.id).unwrap_or_default());
            let local = consumers.iter().map(|(service, paths)| (service.clone(), paths.local.clone())).collect();
            (machine.id.clone(), Publications { bindings, local, active: paths.addresses.get(machine.id.name()).cloned() })
        });
        let publications = publications.collect();
        Self { links: reached.into_iter().map(|(source, destination, _, addresses)| ((source.clone(), destination.clone()), addresses)).collect(), publications }
    }

    pub(crate) async fn values<'request: 'definition, 'definition, 'record>(
        &self,
        (machine, docker, project): (&Id<{ Kind::Machine }>, &Docker, &Project),
        (view, placement): (View<'definition>, &'definition Placement),
        (record, hosted): (&'record Record, &BTreeMap<&Name, &'record DatabaseEndpoint>),
        requests: impl IntoIterator<Item = (&'request App, &'request Key)>,
        trust: Option<String>,
    ) -> Result<Connections<'definition, 'record>, DeploymentError> {
        let connections = Connections::new((machine, project), (view, placement), trust);
        let requested = requests.into_iter().filter_map(|(app, key)| match connections.bindings.get(view, app, key) {
            Ok(Some(Binding::Process(_) | Binding::Endpoint(_) | Binding::Granted(_))) => None,
            Ok(Some(Binding::Service(binding))) => Some(Ok((binding.instance.name(), binding.instance))),
            Ok(None) => Some(Err(Site::from(&app.id).refuse(format!("has no resource `{key}`")).into())),
            Err(error) => Some(Err(error.into())),
        });
        let requested = requested.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let stored = serving(record)
            .into_iter()
            .filter(|(name, _)| requested.contains_key(name))
            .map(|(name, service)| {
                let endpoint = hosted.get(&name).copied().map_or(service.endpoint, ServiceEndpoint::Database);
                (name, Serving { endpoint, ..service })
            })
            .collect();
        let services = requested.into_values().filter_map(|instance| self.candidates(machine, instance, &stored).transpose());
        let services = services.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let targets = services.values().filter(|_| connections.trust.is_none()).flat_map(|(link, ports)| link.iter().cartesian_product(ports));
        let endpoints = targets.map(|(&address, port)| SocketAddr::new(address, port.get())).collect::<BTreeSet<_>>();
        let unreached = docker.unreachable(project, &endpoints, Ready::within().into()).await.map_err(|source| PathError::Unreported(machine.clone(), Box::new(source)))?;
        let hosts = services.into_iter().map(|(service, (link, ports))| {
            let dialed = link.nonempty_iter().map(|&address| (address, ports.iter().map(|port| SocketAddr::new(address, port.get())).collect()));
            Ok::<_, PathError>((service.clone(), answering(machine, dialed, &unreached)?))
        });
        let hosts = hosts.collect::<Result<_, _>>()?;
        Ok(Connections { stored, hosts, ..connections })
    }

    fn candidates<'held>(
        &'held self,
        machine: &Id<{ Kind::Machine }>,
        instance: &'held Instance<InstancePlacement>,
        stored: &BTreeMap<Name, Serving<'_>>,
    ) -> Result<Option<(&'held Name, (&'held NEVec<IpAddr>, Vec<NonZero<u16>>))>, DeploymentError> {
        let service = instance.name();
        let (target, published) = match (instance.placed.machine(), stored.get(service).map(|serving| &serving.endpoint)) {
            (None, Some(ServiceEndpoint::Database(_))) => return Ok(None),
            (Some(target), _) if target == machine => return Ok(None),
            (Some(target), Some(ServiceEndpoint::Machine(published))) => (target, published),
            _ => return Err(PlanError::unissued(instance.address(), IssuedValue::Endpoint).into()),
        };
        let link = self.links.get(&(machine.clone(), target.clone())).ok_or_else(|| PathError::Missing(machine.clone(), target.clone()))?;
        let listening = instance.placed.engine().map_or_default(ports).iter().map(|port| published.get(port).copied().ok_or_else(|| PlanError::unissued(instance.address(), IssuedValue::Endpoint)));
        Ok(Some((service, (link, listening.collect::<Result<_, _>>()?))))
    }
}

pub(crate) fn answering<T>(machine: &Id<{ Kind::Machine }>, candidates: impl NonEmptyIterator<Item = (T, Vec<SocketAddr>)>, unreached: &BTreeMap<SocketAddr, DockerError>) -> Result<T, PathError> {
    let dialed = candidates.map(|(candidate, endpoints)| endpoints.iter().find_map(|endpoint| unreached.get_key_value(endpoint)).map_or(Ok(candidate), Err));
    let reached = dialed.reduce(|held, next| held.or_else(|first| next.map_err(|_| first)));
    reached.map_err(|(endpoint, source)| PathError::Unreached { machine: machine.clone(), endpoint: *endpoint, reason: source.to_string() })
}

impl Publications {
    pub(crate) fn publish<'part>(&self, parts: &mut [NEVec<ContainerSpec>], owners: impl Iterator<Item = (&'part Name, ServiceKind)> + Clone, record: &Record, observed: &Observation) {
        let is_proxied = |category: ServiceKind| interface(category).routing == Routing::Proxied;
        let proxied = grouped::<_, _, BTreeSet<_>>(
            owners
                .clone()
                .filter(|(_, category)| is_proxied(*category))
                .filter_map(|(name, _)| Some((&record.instances.get(name)?.ports, self.bindings.get(name)?)))
                .flat_map(|(published, addresses)| published.values().map(|&port| (port, addresses.iter().copied()))),
        );
        let fronted = owners.clone().filter(|(_, category)| is_proxied(*category)).filter_map(|(name, _)| self.local.get(name)).flatten().collect::<BTreeSet<_>>();
        for ((name, category), row) in owners.clone().zip(&mut *parts).flat_map(|(owner, group)| iter::repeat(owner).zip(group)) {
            let consumers = match category {
                ServiceKind::ReverseProxy => fronted.clone(),
                _ => self.local.get(name).into_iter().flatten().filter(|_| !is_proxied(category)).collect(),
            };
            let owner = &row.project.name;
            let networks = consumers.into_iter().map(|consumer| SharedNetwork { owner: owner.clone(), peer: ownership::project(&consumer.backend, consumer.environment.name()).name });
            *row = row.clone().sharing(networks.collect_vec());
        }
        let hosts = owners.zip(parts).flat_map(|(owner, group)| iter::repeat(owner).zip(group));
        let published = hosts.filter_map(|(owner, row)| Some((owner, &row.name, row.body.host_config.as_mut().filter(|host| host.port_bindings.is_some())?)));
        for ((name, category), container, host) in published {
            let prior = observed.containers.iter().find(|held| name_of(held) == Some(container));
            let active = requested(prior.and_then(|held| held.host_config.as_ref())).filter(|binding| binding.port.is_some() && binding.address.is_some_and(|ip| self.is_active(ip))).collect_vec();
            let addresses = self.bindings.get(name);
            let bindings = requested(Some(host)).flat_map(|binding| {
                let selected = match (binding.port, category) {
                    (None, _) => None,
                    (Some(port), ServiceKind::ReverseProxy) => proxied.get(&port),
                    (Some(_), _) => addresses,
                };
                let retained = active.iter().filter(move |held| (held.container, held.port) == (binding.container, binding.port)).copied();
                let added = selected.into_iter().flatten().map(move |&ip| PublishedPort { address: Some(ip), ..binding });
                iter::once(binding).chain(added).chain(retained)
            });
            host.port_bindings = Some(publish(bindings.sorted_unstable().dedup()));
        }
    }

    fn is_active(&self, address: IpAddr) -> bool { private_address(address) && self.active.as_ref().is_none_or(|live| live.contains(&address)) }
}
