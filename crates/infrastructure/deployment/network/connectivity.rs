use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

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
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana::resource::connection::Property;
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::{PublishedPort, publish, requested};
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, interface, ports};
use zirbana_placement::connection::{Access, Binding, Bindings, HostedEndpoint, ServiceEndpoint, Serving};
use zirbana_placement::network::{Routes, private_address};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement};

use crate::DeploymentError;
use crate::application::container::hostnames;
use crate::record::Record;
use crate::services::serving;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Connectivity {
    links: BTreeMap<(Id<{ Kind::Machine }>, Id<{ Kind::Machine }>), NEVec<IpAddr>>,
    pub publications: BTreeMap<Id<{ Kind::Machine }>, Publications>,
}

pub(crate) struct Connections<'definition, 'record> {
    document: &'definition Document,
    bindings: Bindings<'definition, InstancePlacement>,
    stored: BTreeMap<Name, Serving<'record>>,
    hosts: BTreeMap<Name, IpAddr>,
    processes: BTreeMap<ProcessReference, Host<String>>,
    proxy: Option<&'definition Name>,
    native_project: Option<String>,
}

impl Connections<'_, '_> {
    fn access(&self) -> Access<'_> { self.native_project.as_deref().map_or(Access::Private { proxy: self.proxy, hosts: &self.hosts }, |project| Access::Host { hosts: &self.hosts, project }) }

    pub(crate) fn app(&self, app: &App) -> Result<Vec<(VariableName, SecretString)>, DeploymentError> { Ok(self.bindings.connect(self.document, app, &self.stored, self.access(), &self.processes)?) }

    pub(crate) fn field(&self, app: &App, key: &Key, field: Property) -> Result<SecretString, DeploymentError> {
        Ok(self.bindings.field(self.document, app, (key, field), &self.stored, self.access(), &self.processes)?)
    }

    pub(crate) fn authorities(&self) -> BTreeMap<String, String> { self.access().authorities(&self.stored) }
}

pub(crate) struct Paths<'deployment> {
    pub environment: &'deployment Environment,
    pub placement: &'deployment Placement,
    pub routes: &'deployment Routes,
    pub addresses: BTreeMap<&'deployment Name, BTreeSet<IpAddr>>,
}

#[derive(Default)]
pub(crate) struct Publications {
    bindings: BTreeMap<Name, BTreeSet<IpAddr>>,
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

// --- [CONNECTIONS]

impl Connectivity {
    pub(crate) fn observe(paths: &Paths<'_>) -> Self {
        let connections = paths.placement.connections();
        let reached = connections.iter().filter_map(|(&[source, destination], instances)| Some((source, destination, instances, paths.between(source, destination).ok()?))).collect::<Vec<_>>();
        let bindings = reached.iter().flat_map(|(_, destination, instances, addresses)| instances.iter().map(move |&instance| (*destination, [(instance.clone(), addresses.iter().copied())])));
        let mut bindings = grouped::<_, _, Vec<_>>(bindings);
        let publications = paths.environment.machines.iter().map(|machine| {
            let bindings = grouped(bindings.remove(&machine.id).unwrap_or_default());
            (machine.id.clone(), Publications { bindings, active: paths.addresses.get(machine.id.name()).cloned() })
        });
        let publications = publications.collect();
        Self { links: reached.into_iter().map(|(source, destination, _, addresses)| ((source.clone(), destination.clone()), addresses)).collect(), publications }
    }

    pub(crate) async fn values<'definition, 'record>(
        &self,
        (machine, docker, project): (&Id<{ Kind::Machine }>, &Docker, &Project),
        (document, placement): (&'definition Document, &'definition Placement),
        (record, hosted): (&'record Record, &BTreeMap<&Name, &'record HostedEndpoint>),
        requests: impl IntoIterator<Item = (&'definition App, &'definition Key)>,
        runs_on_host: bool,
    ) -> Result<Connections<'definition, 'record>, DeploymentError> {
        let instances = &placement.resources.instances;
        let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy && instance.placed.machine() == Some(machine)).map(Instance::name);
        let bindings = Bindings::new(instances);
        let requested = requests.into_iter().filter_map(|(app, key)| match bindings.get(app, key) {
            Ok(Some(Binding::Process(_))) => None,
            Ok(Some(Binding::Service(binding))) => Some(Ok((binding.instance.name(), binding.instance))),
            Ok(None) => Some(Err(Site::from(&app.id).refuse(format!("has no resource `{key}`")).into())),
            Err(error) => Some(Err(error.into())),
        });
        let requested = requested.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let stored = serving(record)
            .into_iter()
            .filter(|(name, _)| requested.contains_key(name))
            .map(|(name, service)| {
                let endpoint = hosted.get(&name).copied().map_or(service.endpoint, ServiceEndpoint::Hosted);
                (name, Serving { endpoint, ..service })
            })
            .collect();
        let services = requested.into_values().filter_map(|instance| self.candidates(machine, instance, &stored).transpose());
        let services = services.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let targets = services.values().filter(|_| !runs_on_host).flat_map(|(link, ports)| link.iter().cartesian_product(ports));
        let endpoints = targets.map(|(&address, port)| SocketAddr::new(address, port.get())).collect::<BTreeSet<_>>();
        let unreached = docker.unreachable(project, &endpoints, Ready::within().into()).await.map_err(|source| PathError::Unreported(machine.clone(), Box::new(source)))?;
        let hosts = services.into_iter().map(|(service, (link, ports))| {
            let dialed = link.nonempty_iter().map(|&address| {
                let failed = ports.iter().find_map(|port| unreached.get_key_value(&SocketAddr::new(address, port.get())));
                failed.map_or(Ok(address), Err)
            });
            let reached = dialed.reduce(|held, next| held.or_else(|first| next.map_err(|_| first)));
            let address = reached.map_err(|(endpoint, source)| PathError::Unreached { machine: machine.clone(), endpoint: *endpoint, reason: source.to_string() })?;
            Ok::<_, PathError>((service.clone(), address))
        });
        let hosts = hosts.collect::<Result<_, _>>()?;
        let single = placement.runs_on(machine).filter(|(_, copies)| *copies == NonZero::<usize>::MIN);
        let processes = hostnames(project, single.filter(|_| !runs_on_host).map(|(run, copies)| (&run.process, Some(copies))));
        Ok(Connections { document, bindings, stored, hosts, processes, proxy, native_project: runs_on_host.then(|| project.to_string()) })
    }

    fn candidates<'held>(
        &'held self,
        machine: &Id<{ Kind::Machine }>,
        instance: &'held Instance<InstancePlacement>,
        stored: &BTreeMap<Name, Serving<'_>>,
    ) -> Result<Option<(&'held Name, (&'held NEVec<IpAddr>, Vec<NonZero<u16>>))>, DeploymentError> {
        let service = instance.name();
        let (target, published) = match (instance.placed.machine(), stored.get(service).map(|serving| &serving.endpoint)) {
            (None, Some(ServiceEndpoint::Hosted(_))) => return Ok(None),
            (Some(target), _) if target == machine => return Ok(None),
            (Some(target), Some(ServiceEndpoint::Machine(published))) => (target, published),
            _ => return Err(PlanError::unrecorded(service).into()),
        };
        let link = self.links.get(&(machine.clone(), target.clone())).ok_or_else(|| PathError::Missing(machine.clone(), target.clone()))?;
        let listening = instance.placed.engine().map_or_default(ports).iter().map(|&port| published.get(&port).copied().ok_or_else(|| PlanError::unpublished(service, &[port])));
        Ok(Some((service, (link, listening.collect::<Result<_, _>>()?))))
    }
}

impl Publications {
    pub(crate) fn publish<'part>(&self, parts: &mut [NEVec<ContainerSpec>], owners: impl Iterator<Item = (&'part Name, ServiceKind)> + Clone, record: &Record, observed: &Observation) {
        let proxied = grouped::<_, _, BTreeSet<_>>(
            owners
                .clone()
                .filter(|(_, category)| interface(*category).routing == Routing::Proxied)
                .filter_map(|(name, _)| Some((&record.instances.get(name)?.ports, self.bindings.get(name)?)))
                .flat_map(|(published, addresses)| published.values().map(|&port| (port, addresses.iter().copied()))),
        );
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
