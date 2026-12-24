use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::PortBinding;
use ipnet::IpNet;
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use zirbana::app::process::Ready;
use zirbana::app::{App, Setting};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_machine::MachineError;
use zirbana_machine::facts::network::Interface;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, interface, ports};
use zirbana_placement::connection::{Access, Binding, HostedEndpoint, ServiceEndpoint, Serving};
use zirbana_placement::network::{PathKind, PrivatePath, Routes, private_address};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::container::hostnames;
use crate::record::Record;
use crate::services::serving;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Connectivity {
    instances: Vec<Instance<InstancePlacement>>,
    machines: BTreeMap<Name, Id<{ Kind::Machine }>>,
    links: BTreeMap<(Id<{ Kind::Machine }>, Id<{ Kind::Machine }>), Result<NEVec<IpAddr>, Arc<PathError>>>,
    publications: BTreeMap<Id<{ Kind::Machine }>, Publications>,
}

pub(crate) struct Paths<'deployment> {
    pub environment: &'deployment Environment,
    pub placement: &'deployment Placement,
    pub routes: &'deployment Routes,
    pub interfaces: &'deployment BTreeMap<Name, Result<Vec<Interface>, Arc<MachineError>>>,
    pub attachments: &'deployment BTreeMap<Name, NetworkAttachment>,
    pub peerings: &'deployment BTreeSet<(Name, Name)>,
}

#[derive(Default)]
pub(crate) struct Publications {
    bindings: BTreeMap<Name, BTreeSet<IpAddr>>,
    active: Option<BTreeSet<IpAddr>>,
}

type Candidates = BTreeMap<Name, Vec<(IpAddr, Vec<SocketAddr>)>>;

pub(crate) struct Bindings {
    pub values: BTreeMap<Id<{ Kind::App }>, Vec<(VariableName, SecretString)>>,
    pub refused: Vec<(Id<{ Kind::App }>, DeploymentError)>,
}

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("no private path from {source_machine} to {destination}")]
    Missing { source_machine: Id<{ Kind::Machine }>, destination: Id<{ Kind::Machine }> },
    #[error("the provider attachment does not support the private path from {source_machine} to {destination} on {network}")]
    Attachment { source_machine: Id<{ Kind::Machine }>, destination: Id<{ Kind::Machine }>, network: Name },
    #[error("{machine} is unavailable for private connectivity")]
    Unavailable { machine: Id<{ Kind::Machine }> },
    #[error("could not observe active interfaces on {machine}")]
    Interfaces {
        machine: Id<{ Kind::Machine }>,
        #[source]
        source: Arc<MachineError>,
    },
    #[error("{machine} has no uniquely observed private address in {subnet}")]
    Address { machine: Id<{ Kind::Machine }>, subnet: IpNet },
    #[error("could not observe connections from the application network on {machine}")]
    Probe {
        machine: Id<{ Kind::Machine }>,
        #[source]
        source: Box<DeploymentError>,
    },
    #[error("{machine} could not reach {endpoint} from the application network")]
    Connection {
        machine: Id<{ Kind::Machine }>,
        endpoint: SocketAddr,
        #[source]
        source: Arc<DockerError>,
    },
}

impl Paths<'_> {
    pub(crate) fn active(&self, machine: &Id<{ Kind::Machine }>) -> Result<impl Iterator<Item = IpAddr> + '_, Arc<PathError>> {
        let interfaces = self
            .interfaces
            .get(machine.name())
            .ok_or_else(|| Arc::new(PathError::Unavailable { machine: machine.clone() }))?
            .as_ref()
            .map_err(|source| Arc::new(PathError::Interfaces { machine: machine.clone(), source: Arc::clone(source) }))?;
        Ok(interfaces.iter().flat_map(Interface::routable_addresses))
    }

    pub(crate) fn between(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Result<NEVec<IpAddr>, Arc<PathError>> {
        let mut failed = None;
        let addresses = self
            .routes
            .between(source, destination)
            .iter()
            .filter_map(|path| match self.address(path, source, destination) {
                Ok(address) => Some(address),
                Err(error) => {
                    failed.get_or_insert(error);
                    None
                }
            })
            .unique()
            .collect();
        NEVec::try_from_vec(addresses).ok_or_else(|| failed.unwrap_or_else(|| Arc::new(PathError::Missing { source_machine: source.clone(), destination: destination.clone() })))
    }

    fn address(&self, path: &PrivatePath, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Result<IpAddr, Arc<PathError>> {
        let source_attachment = self.attachments.get(source.name());
        let destination_attachment = self.attachments.get(destination.name());
        let belongs = |other: Option<&NetworkAttachment>| source_attachment.zip(other).is_some_and(|(local, other)| local.provider == other.provider && local.network == other.network);
        let declared = self.environment.networks.iter().find(|network| Some(network.id.name()) == path.network.as_ref());
        let routed = match &path.kind {
            None => declared.is_some_and(|network| network.provider.is_none() || belongs(destination_attachment)),
            Some(PathKind::Peering { destination_network }) => declared.is_some_and(|source_network| {
                let source_network = source_network.id.name();
                let pair = (source_network.min(destination_network).clone(), source_network.max(destination_network).clone());
                self.peerings.contains(&pair) && source_attachment.zip(destination_attachment).is_some_and(|(left, right)| left.provider == right.provider && left.network != right.network)
            }),
            Some(PathKind::Gateway { machine }) => {
                let gateway = self.attachments.get(machine.name());
                match declared {
                    Some(network) if belongs(gateway) && belongs(destination_attachment) && gateway.is_some_and(|gateway| gateway.ip_forwarding) => self.active(machine)?.any(|address| {
                        private_address(address)
                            && address.is_ipv4() == path.source.addr().is_ipv4()
                            && network.subnets.iter().any(|subnet| subnet.machines.contains(machine) && subnet.cidr.contains(&address))
                    }),
                    _ => false,
                }
            }
            Some(PathKind::Overlay) => true,
        };
        routed.ok_or_else(|| {
            Arc::new(match &path.network {
                Some(network) => PathError::Attachment { source_machine: source.clone(), destination: destination.clone(), network: network.clone() },
                None => PathError::Missing { source_machine: source.clone(), destination: destination.clone() },
            })
        })?;
        self.active(source)?.any(|address| path.accepts_source(address)).ok_or_else(|| Arc::new(PathError::Address { machine: source.clone(), subnet: path.source }))?;
        path.address(self.active(destination)?).ok_or_else(|| Arc::new(PathError::Address { machine: destination.clone(), subnet: path.destination }))
    }
}

impl Connectivity {
    pub(crate) fn observe(document: &Document, paths: &Paths<'_>) -> Self {
        let placement = paths.placement;
        let machines = placement
            .resources
            .instances
            .iter()
            .filter_map(|source| match &source.placed.hosting {
                Hosting::Machine { on, .. } => Some((source.name().clone(), on.clone())),
                Hosting::Provider(_) => None,
            })
            .collect::<BTreeMap<_, _>>();
        let sources = grouped::<_, _, BTreeSet<_>>(placement.processes.iter().map(|run| (&run.process.app, run.on.iter().map(|(machine, _)| machine))));
        let resolver = zirbana_placement::connection::Bindings::new(&placement.resources.instances);
        let pairs = grouped::<_, _, BTreeSet<_>>(document.apps.iter().flat_map(|app| {
            let placed = sources.get(&app.id).into_iter().flatten().copied();
            let machines = &machines;
            resolver
                .resolve(app)
                .filter_map(|(_, _, row)| match row {
                    Ok(Binding::Service(row)) => Some(row.instance.name()),
                    _ => None,
                })
                .flat_map(move |instance| {
                    let target = machines.get(instance);
                    target.into_iter().flat_map({
                        let placed = placed.clone();
                        move |destination| placed.clone().filter(move |&source| source != destination).map(move |source| ((source, destination), [instance]))
                    })
                })
        }));
        let mut publications = paths
            .environment
            .machines
            .iter()
            .map(|machine| {
                let active = paths.active(&machine.id).ok().map(|addresses| addresses.filter(|&ip| private_address(ip)).collect());
                (machine.id.clone(), Publications { bindings: BTreeMap::new(), active })
            })
            .collect::<BTreeMap<_, _>>();
        let links = pairs
            .into_iter()
            .map(|((source, destination), names)| {
                let link = paths.between(source, destination);
                if let Ok(addresses) = &link {
                    let host = publications.entry(destination.clone()).or_default();
                    names.into_iter().for_each(|instance| {
                        host.bindings.entry(instance.clone()).or_default().extend(addresses.iter().copied());
                    });
                }
                ((source.clone(), destination.clone()), link)
            })
            .collect();
        Self { instances: placement.resources.instances.clone(), machines, links, publications }
    }

    pub(crate) fn publications(&self, machine: &Id<{ Kind::Machine }>) -> Option<&Publications> { self.publications.get(machine) }

    pub(crate) async fn values(
        &self,
        (machine, docker, project): (&Id<{ Kind::Machine }>, &Docker, &Project),
        (document, placement): (&Document, &Placement),
        (record, hosted): (&Record, &BTreeMap<Name, HostedEndpoint>),
        ready: &BTreeSet<Name>,
        secrets: &BTreeMap<String, SecretString>,
        bound: NonZero<usize>,
    ) -> Bindings {
        let assigned = placement.processes.iter().filter(|run| run.on.iter().any(|(host, _)| host == machine)).map(|run| &run.process.app).collect::<BTreeSet<_>>();
        let proxy = placement.resources.instances.iter().find_map(|instance| match &instance.placed.hosting {
            Hosting::Machine { on, .. } if on == machine && instance.category == ServiceKind::ReverseProxy => Some(instance.name()),
            _ => None,
        });
        let mut stored = serving(record);
        for (name, endpoint) in hosted {
            if let Some(service) = stored.get_mut(name) {
                service.endpoint = ServiceEndpoint::Hosted(endpoint);
            }
        }
        let resolver = zirbana_placement::connection::Bindings::new(&self.instances);
        let requested = document.apps.iter().filter(|app| assigned.contains(&app.id)).map(|app| (app, self.candidates(machine, (&resolver, app), &stored, ready))).collect::<Vec<_>>();
        let endpoints = requested.iter().filter_map(|(_, request)| request.as_ref().ok()).flat_map(BTreeMap::values).flatten().flat_map(|(_, endpoints)| endpoints).copied().collect::<BTreeSet<_>>();
        let measured = async {
            if endpoints.is_empty() {
                return Ok(BTreeMap::new());
            }
            crate::application::ready_bridge(docker, project).await?;
            let window = core::time::Duration::from(Ready::within());
            Ok::<_, DeploymentError>(docker.reachable(project, &endpoints, bound, window).await?.into_iter().filter_map(|(endpoint, outcome)| Some((endpoint, Arc::new(outcome.err()?)))).collect())
        }
        .await
        .map_err(|source| Arc::new(PathError::Probe { machine: machine.clone(), source: Box::new(source) }));
        let single = placement.runs_on(machine).filter(|(_, copies)| *copies == NonZero::<usize>::MIN);
        let names = hostnames(project, single.map(|(run, copies)| (&run.process, Some(copies))));
        let (values, refused) = requested.into_iter().partition_map(|(app, requested)| {
            let determined = requested.and_then(|candidates| {
                let hosts = candidates.into_iter().map(|(service, candidates)| self.reached(machine, service, candidates, measured.as_ref().map_err(Arc::clone)?)).collect::<Result<_, _>>()?;
                let bindings = resolver
                    .connect(document, app, &stored, Access::Private { proxy, hosts: &hosts }, &names)
                    .map_err(|errors| DeploymentError::Driver(errors.into_nonempty_iter().map(crate::DriverError::from).collect()))?;
                let secret = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {}));
                let settings = secret.filter_map(|(key, _)| Some((VariableName::from(key), secrets.get(app_variable(&app.id, key).as_ref())?.clone())));
                Ok(bindings.into_iter().chain(settings).collect())
            });
            match determined {
                Ok(values) => Either::Left((app.id.clone(), values)),
                Err(error) => Either::Right((app.id.clone(), error)),
            }
        });
        Bindings { values, refused }
    }

    fn candidates(
        &self,
        machine: &Id<{ Kind::Machine }>,
        (resolver, app): (&zirbana_placement::connection::Bindings<'_, InstancePlacement>, &App),
        stored: &BTreeMap<Name, Serving<'_>>,
        ready: &BTreeSet<Name>,
    ) -> Result<Candidates, DeploymentError> {
        let mut hosts = BTreeMap::new();
        for (_, _, binding) in resolver.resolve(app) {
            let Binding::Service(binding) = binding? else { continue };
            let service = binding.instance.name();
            let unrecorded = || PlanError::unrecorded(service);
            let endpoint = stored.get(service).map(|serving| &serving.endpoint);
            let engine = match (&binding.instance.placed.hosting, endpoint) {
                (Hosting::Machine { engine, .. }, _) => *engine,
                (Hosting::Provider(_), Some(ServiceEndpoint::Hosted(_))) => continue,
                (Hosting::Provider(_), _) => return Err(unrecorded().into()),
            };
            let target = self.machines.get(service).ok_or_else(unrecorded)?;
            if machine == target {
                continue;
            }
            let missing = || Arc::new(PathError::Missing { source_machine: machine.clone(), destination: target.clone() });
            let link = self.links.get(&(machine.clone(), target.clone())).ok_or_else(missing)?.as_ref().map_err(Arc::clone)?;
            ready.contains(target.name()).ok_or_else(|| Arc::new(PathError::Unavailable { machine: target.clone() }))?;
            let Some(ServiceEndpoint::Machine(published)) = endpoint else { return Err(unrecorded().into()) };
            let published = ports(engine).iter().map(|&port| published.get(&port).copied().ok_or_else(|| PlanError::unpublished(service, &[port])));
            let published = published.collect::<Result<Vec<_>, _>>()?;
            hosts.insert(service.clone(), link.iter().map(|&address| (address, published.iter().map(|port| SocketAddr::new(address, port.get())).collect())).collect());
        }
        Ok(hosts)
    }

    fn reached(
        &self,
        machine: &Id<{ Kind::Machine }>,
        service: Name,
        candidates: Vec<(IpAddr, Vec<SocketAddr>)>,
        failed: &BTreeMap<SocketAddr, Arc<DockerError>>,
    ) -> Result<(Name, IpAddr), Arc<PathError>> {
        let mut failures = None;
        let accepted = candidates.into_iter().find_map(|(address, endpoints)| match endpoints.into_iter().find_map(|endpoint| Some((endpoint, failed.get(&endpoint)?))) {
            Some((endpoint, source)) => {
                failures.get_or_insert_with(|| Arc::new(PathError::Connection { machine: machine.clone(), endpoint, source: Arc::clone(source) }));
                None
            }
            None => Some(address),
        });
        let missing = || Arc::new(PathError::Missing { source_machine: machine.clone(), destination: self.machines.get(&service).unwrap_or(machine).clone() });
        accepted.ok_or_else(|| failures.unwrap_or_else(missing)).map(|address| (service, address))
    }
}

impl Publications {
    pub(crate) fn publish<'part>(&self, parts: &mut [NEVec<ContainerSpec>], owners: impl IntoIterator<Item = (&'part Name, ServiceKind)>, record: &Record, observed: &Observation) {
        let owners = owners.into_iter().collect::<Vec<_>>();
        let proxied = grouped::<_, _, BTreeSet<_>>(
            owners
                .iter()
                .filter(|(_, category)| interface(*category).routing == Routing::Proxied)
                .filter_map(|(name, _)| Some((&record.instances.get(*name)?.ports, self.bindings.get(*name)?)))
                .flat_map(|(published, addresses)| published.values().map(|&port| (port, addresses.iter().copied()))),
        );
        for ((name, category), group) in owners.into_iter().zip(parts) {
            for row in group {
                let prior = observed
                    .containers
                    .iter()
                    .find(|held| held.name.as_deref().is_some_and(|held| held.trim_start_matches('/') == row.name))
                    .and_then(|held| held.host_config.as_ref()?.port_bindings.as_ref());
                let published = row.body.host_config.iter_mut().filter_map(|host| host.port_bindings.as_mut()).flatten().filter_map(|(port, bindings)| Some((port, bindings.as_mut()?)));
                for (container, bindings) in published {
                    let held = prior.and_then(|prior| prior.get(container)).into_iter().flatten().flatten().collect::<Vec<_>>();
                    let additional = bindings.iter().filter_map(|binding| Some((binding, binding.host_port.as_deref()?.parse::<NonZero<u16>>().ok()?))).flat_map(|(binding, port)| {
                        let addresses = if category == ServiceKind::ReverseProxy { proxied.get(&port) } else { self.bindings.get(name) };
                        let retained = held.iter().filter(|held| held.host_port == binding.host_port).filter_map(|held| held.host_ip.as_deref()?.parse().ok()).filter(|&ip| self.is_active(ip));
                        addresses.into_iter().flatten().copied().chain(retained).map(move |ip| (ip, port)).collect::<Vec<_>>()
                    });
                    let additional = additional.collect::<BTreeSet<_>>().into_iter().map(|(ip, port)| PortBinding { host_ip: Some(ip.to_string()), host_port: Some(port.to_string()) });
                    let additional = additional.filter(|binding| !bindings.contains(binding)).collect::<Vec<_>>();
                    bindings.extend(additional);
                }
            }
        }
    }

    fn is_active(&self, address: IpAddr) -> bool { private_address(address) && self.active.as_ref().is_none_or(|live| live.contains(&address)) }
}
