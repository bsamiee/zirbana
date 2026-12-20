use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::PortBinding;
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use zirbana_docker::container::Wanted;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::DockerError;
use zirbana_docker::project::{Project, network};
use zirbana_docker::readiness::{DIGEST, PIN};
use zirbana_docker::rollout::ProjectObservation;
use zirbana_document::application::{Setting, app_secret};
use zirbana_document::catalog::{Routing, interface, ports};
use zirbana_document::category::Category;
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::error::grouped;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::{Name, VariableName};
use zirbana_document::process::Ready;
use zirbana_image::acquisition::Image;
use zirbana_machine::MachineError;
use zirbana_machine::network::Interface;
use zirbana_plan::connection::{Access, Binding, HostedEndpoint, ServiceEndpoint};
use zirbana_plan::services::{Hosting, Instance, Placed};
use zirbana_plan::placement::Placement;
use zirbana_plan::PlanError;
use zirbana_plan::network::{PathKind, PrivatePath, Routes, private_address};
use zirbana_state::record::Record;
use zirbana_vendors::network::Attachment;

use crate::DeploymentError;
use crate::services::serving;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Connectivity {
    instances: Vec<Instance<Placed>>,
    machines: BTreeMap<Name, Id<{ Kind::Machine }>>,
    links: BTreeMap<(Id<{ Kind::Machine }>, Id<{ Kind::Machine }>), Result<NEVec<IpAddr>, Arc<PathError>>>,
    publications: BTreeMap<Id<{ Kind::Machine }>, Publications>,
}

pub(crate) struct Paths<'deployment> {
    pub environment: &'deployment Environment,
    pub placement: &'deployment Placement,
    pub routes: &'deployment Routes,
    pub interfaces: &'deployment BTreeMap<Name, Result<Vec<Interface>, Arc<MachineError>>>,
    pub attachments: &'deployment BTreeMap<Name, Attachment>,
    pub peerings: &'deployment BTreeSet<(Name, Name)>,
}

#[derive(Default)]
pub(crate) struct Publications {
    bindings: BTreeMap<Name, BTreeSet<IpAddr>>,
    active: Option<BTreeSet<IpAddr>>,
}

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
                Err(error) => { failed.get_or_insert(error); None }
            })
            .unique()
            .collect();
        NEVec::try_from_vec(addresses).ok_or_else(|| failed.unwrap_or_else(|| Arc::new(PathError::Missing { source_machine: source.clone(), destination: destination.clone() })))
    }

    fn address(&self, path: &PrivatePath, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Result<IpAddr, Arc<PathError>> {
        let source_attachment = self.attachments.get(source.name());
        let destination_attachment = self.attachments.get(destination.name());
        let belongs = |other: Option<&Attachment>| source_attachment.zip(other).is_some_and(|(local, other)| local.provider == other.provider && local.vpc == other.vpc);
        let declared = self.environment.networks.iter().find(|network| Some(&network.name) == path.network.as_ref());
        let routed = match &path.kind {
            None => declared.is_some_and(|network| network.provider.is_none() || belongs(destination_attachment)),
            Some(PathKind::Peering { destination_network }) => declared.is_some_and(|source_network| {
                let source_network = &source_network.name;
                let pair = (source_network.min(destination_network).clone(), source_network.max(destination_network).clone());
                self.peerings.contains(&pair) && source_attachment.zip(destination_attachment).is_some_and(|(left, right)| left.provider == right.provider && left.vpc != right.vpc)
            }),
            Some(PathKind::Gateway { machine }) => {
                let gateway = self.attachments.get(machine.name());
                match declared {
                    Some(network) if belongs(gateway) && belongs(destination_attachment) && gateway.is_some_and(|gateway| gateway.forwarding) =>
                        self.active(machine)?.any(|address| {
                            private_address(address)
                                && address.is_ipv4() == path.source.addr().is_ipv4()
                                && network.subnets.iter().any(|subnet| subnet.machines.contains(machine) && subnet.cidr.contains(&address))
                        }),
                    _ => false,
                }
            }
            Some(PathKind::Overlay) => true,
        };
        routed.ok_or_else(|| Arc::new(match &path.network {
            Some(network) => PathError::Attachment { source_machine: source.clone(), destination: destination.clone(), network: network.clone() },
            None => PathError::Missing { source_machine: source.clone(), destination: destination.clone() },
        }))?;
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
            .filter_map(|source| match &source.placed.form {
                Hosting::Machine { on, .. } => Some((source.name().clone(), on.clone())),
                Hosting::Vendor(_) => None,
            })
            .collect::<BTreeMap<_, _>>();
        let sources = grouped::<_, _, BTreeSet<_>>(placement.processes.iter().map(|run| (&run.process.app, run.on.iter().map(|(machine, _)| machine))));
        let resolver = zirbana_plan::connection::Bindings::new(&placement.resources.instances);
        let pairs = grouped::<_, _, BTreeSet<_>>(document.apps.iter().flat_map(|app| {
            let placed = sources.get(&app.id).into_iter().flatten().copied();
            let machines = &machines;
            resolver.resolve(app)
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
        let proxy = placement.resources.instances.iter().find_map(|instance| match &instance.placed.form {
            Hosting::Machine { on, .. } if on == machine && instance.category == Category::ReverseProxy => Some(instance.name()),
            _ => None,
        });
        let mut stored = serving(record);
        for (name, endpoint) in hosted {
            if let Some(service) = stored.get_mut(name) {
                service.endpoint = ServiceEndpoint::Hosted(endpoint);
            }
        }
        let resolver = zirbana_plan::connection::Bindings::new(&self.instances);
        let requested = document
            .apps
            .iter()
            .filter(|app| assigned.contains(&app.id))
            .map(|app| {
                let decision = (|| {
                    let mut hosts = BTreeMap::new();
                    for binding in resolver.resolve(app).map(|(_, _, binding)| binding) {
                        let Binding::Service(binding) = binding? else { continue };
                        let service = binding.instance.name();
                        let member = match &binding.instance.placed.form {
                            Hosting::Machine { member, .. } => *member,
                            Hosting::Vendor(_) => {
                                hosted.contains_key(service).ok_or_else(|| PlanError::Unrecorded { instance: service.clone() })?;
                                continue;
                            }
                        };
                        let target = self.machines.get(service).ok_or_else(|| PlanError::Unrecorded { instance: service.clone() })?;
                        if machine == target {
                            continue;
                        }
                        let link = self
                            .links
                            .get(&(machine.clone(), target.clone()))
                            .ok_or_else(|| Arc::new(PathError::Missing { source_machine: machine.clone(), destination: target.clone() }))?
                            .as_ref()
                            .map_err(Arc::clone)?;
                        ready.contains(target.name()).then_some(()).ok_or_else(|| Arc::new(PathError::Unavailable { machine: target.clone() }))?;
                        let serving = stored.get(service).ok_or_else(|| PlanError::Unrecorded { instance: service.clone() })?;
                        let ServiceEndpoint::Machine(ports_by_number) = serving.endpoint else { return Err(PlanError::Unrecorded { instance: service.clone() }.into()) };
                        let published = ports(member)
                            .iter()
                            .map(|&port| ports_by_number.get(&port).copied().ok_or_else(|| PlanError::Unported { ports: NEVec::new(zirbana_document::catalog::InstancePort { instance: service.clone(), port }) }))
                            .collect::<Result<Vec<_>, _>>()?;
                        let candidates = link.iter().map(|&address| {
                            (address, published.iter().map(|port| SocketAddr::new(address, port.get())).collect::<Vec<_>>())
                        }).collect::<Vec<_>>();
                        hosts.insert(service.clone(), candidates);
                    }
                    Ok::<_, DeploymentError>(hosts)
                })();
                (app, decision)
            })
            .collect::<Vec<_>>();
        let endpoints = requested
            .iter()
            .filter_map(|(_, request)| request.as_ref().ok())
            .flat_map(BTreeMap::values)
            .flatten()
            .flat_map(|(_, endpoints)| endpoints.iter().copied())
            .collect::<BTreeSet<_>>();
        let measured = async {
            if endpoints.is_empty() {
                return Ok(BTreeMap::new());
            }
            crate::application::ready_bridge(docker, project).await?;
            zirbana_image::acquisition::acquire(docker, &Image::from_reference(PIN, DIGEST)).await?;
            let window = core::time::Duration::from(Ready::within());
            Ok::<_, DeploymentError>(
                docker.reachable(&network(project).name, &endpoints, bound, window).await?.into_iter().filter_map(|(endpoint, outcome)| Some((endpoint, Arc::new(outcome.err()?)))).collect(),
            )
        }
        .await
        .map_err(|source| Arc::new(PathError::Probe { machine: machine.clone(), source: Box::new(source) }));
        let (values, refused) = requested
            .into_iter()
            .partition_map(|(app, requested)| {
                let determined = (|| {
                    let hosts = requested?.into_iter().map(|(service, candidates)| {
                        let failed = measured.as_ref().map_err(Arc::clone)?;
                        let mut failures = None;
                        let accepted = candidates.into_iter().find_map(|(address, addresses)| match addresses.into_iter().find_map(|endpoint| Some((endpoint, failed.get(&endpoint)?))) {
                            Some((endpoint, source)) => {
                                failures.get_or_insert_with(|| Arc::new(PathError::Connection { machine: machine.clone(), endpoint, source: Arc::clone(source) }));
                                None
                            }
                            None => Some(address),
                        });
                        let missing = || Arc::new(PathError::Missing { source_machine: machine.clone(), destination: self.machines.get(&service).unwrap_or(machine).clone() });
                        accepted.ok_or_else(|| failures.unwrap_or_else(missing)).map(|address| (service, address))
                    }).collect::<Result<BTreeMap<_, _>, _>>()?;
                    let bindings = resolver.connect(document, app, &stored, Access::Private { proxy, hosts: &hosts }, &BTreeMap::new())
                        .map_err(|errors| DeploymentError::Driver(errors.into_nonempty_iter().map(crate::DriverError::from).collect()))?;
                    let settings = app
                        .settings
                        .iter()
                        .filter(|(_, setting)| matches!(setting, Setting::Secret))
                        .filter_map(|(key, _)| Some((VariableName::from(key), secrets.get(app_secret(&app.id, key).as_ref())?.clone())));
                    Ok::<_, DeploymentError>(bindings.into_iter().chain(settings).collect())
                })();
                match determined {
                    Ok(values) => itertools::Either::Left((app.id.clone(), values)),
                    Err(error) => itertools::Either::Right((app.id.clone(), error)),
                }
            });
        Bindings { values, refused }
    }
}

impl Publications {
    pub(crate) fn publish<'part>(
        &self,
        parts: &mut [NEVec<Wanted>],
        owners: impl IntoIterator<Item = (&'part Name, Category)>,
        record: &Record,
        observed: &ProjectObservation,
    ) -> Result<(), DeploymentError> {
        let owners = owners.into_iter().collect::<Vec<_>>();
        let proxied = grouped::<_, _, BTreeSet<_>>(
            owners
                .iter()
                .filter(|(_, category)| interface(*category).routing == Routing::Proxied)
                .filter_map(|(name, _)| {
                    let published = &record.instances.get(*name)?.ports;
                    let addresses = self.bindings.get(*name)?;
                    Some(published.values().map(|&port| (port, addresses.iter().copied())))
                })
                .flatten(),
        );
        let active = self.active.as_ref();
        for ((name, category), group) in owners.into_iter().zip(parts) {
            for row in group {
                let prior = observed
                    .containers
                    .iter()
                    .find(|held| held.name.as_deref().is_some_and(|held| held.trim_start_matches('/') == row.name))
                    .and_then(|held| held.host_config.as_ref()?.port_bindings.as_ref());
                row.configure(|body| {
                    let published = body
                    .host_config
                    .iter_mut()
                    .filter_map(|host| host.port_bindings.as_mut())
                    .flat_map(|bindings| bindings.iter_mut())
                    .filter_map(|(port, bindings)| Some((port, bindings.as_mut()?)));
                for (container, bindings) in published {
                    let additional = bindings
                        .iter()
                        .filter_map(|binding| {
                            let port = binding.host_port.as_deref()?.parse::<NonZero<u16>>().ok()?;
                            let addresses = match category {
                                Category::ReverseProxy => proxied.get(&port),
                                _ => self.bindings.get(name),
                            }
                            .into_iter()
                            .flatten()
                            .copied();
                            let retained = prior
                                .and_then(|prior| prior.get(container))
                                .into_iter()
                                .flatten()
                                .flatten()
                                .filter_map(move |held| {
                                    (held.host_port == binding.host_port)
                                        .then_some(held.host_ip.as_deref())?
                                        .and_then(|ip| ip.parse().ok())
                                        .filter(|&ip| private_address(ip) && active.is_none_or(|live| live.contains(&ip)))
                                });
                            Some(addresses.chain(retained).map(move |ip| (ip, port)))
                        })
                        .flatten()
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .map(|(ip, port)| PortBinding { host_ip: Some(ip.to_string()), host_port: Some(port.to_string()) })
                        .filter(|binding| !bindings.contains(binding))
                        .collect::<Vec<_>>();
                    bindings.extend(additional);
                }
                })?;
            }
        }
        Ok(())
    }
}
