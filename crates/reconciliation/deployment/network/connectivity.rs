use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::PortBinding;
use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_docker::container::Wanted;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Project, config_hash, network};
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
use zirbana_machine::error::MachineError;
use zirbana_machine::interfaces::Interface;
use zirbana_plan::connection::{Access, Binding, bindings, connected};
use zirbana_plan::instances::{Hosting, Instance};
use zirbana_plan::placement::Placement;
use zirbana_plan::error::PlanError;
use zirbana_plan::network::PrivatePath;
use zirbana_state::record::Record;
use zirbana_vendors::network::Attachment;

use crate::error::DeploymentError;
use crate::services::serving;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Connectivity {
    instances: Vec<Instance>,
    machines: BTreeMap<Name, Id<{ Kind::Machine }>>,
    links: BTreeMap<(Id<{ Kind::Machine }>, Id<{ Kind::Machine }>), Result<IpAddr, Arc<ConnectivityError>>>,
    publications: BTreeMap<Id<{ Kind::Machine }>, Publications>,
}

#[derive(Default)]
pub(crate) struct Publications(BTreeMap<Name, BTreeSet<IpAddr>>);

pub(crate) struct Bindings {
    pub values: BTreeMap<Id<{ Kind::App }>, Vec<(VariableName, SecretString)>>,
    pub refused: Vec<(Id<{ Kind::App }>, DeploymentError)>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectivityError {
    #[error("no private path from {source_machine} to {destination}")]
    Missing { source_machine: Id<{ Kind::Machine }>, destination: Id<{ Kind::Machine }> },
    #[error("the provider has no common attachment for {source_machine} and {destination} on {network}")]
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

impl Connectivity {
    pub(crate) fn observe(
        document: &Document,
        named: &Environment,
        placement: &Placement,
        interfaces: &BTreeMap<Name, Result<Vec<Interface>, Arc<MachineError>>>,
        attachments: &BTreeMap<Name, Attachment>,
    ) -> Self {
        let (instances, machines): (Vec<_>, BTreeMap<_, _>) = placement
            .resources
            .instances
            .iter()
            .filter_map(|source| match &source.placed.form {
                Hosting::Machine { member, on } => Some((Instance { placed: *member, ..source.clone() }, (source.name().clone(), on.clone()))),
                Hosting::Vendor(_) => None,
            })
            .unzip();
        let sources = grouped::<_, _, BTreeSet<_>>(placement.processes.iter().map(|run| (&run.process.app, run.on.iter().map(|(machine, _)| machine))));
        let pairs = grouped::<_, _, BTreeSet<_>>(document.apps.iter().flat_map(|app| {
            let placed = sources.get(&app.id).into_iter().flatten().copied();
            let machines = &machines;
            bindings(app, &instances)
                .filter_map(|(_, _, row)| match row {
                    Ok(Binding::Service(row)) => Some(row.instance.name()),
                    _ => None,
                })
                .flat_map(move |instance| {
                    let destination = machines.get(instance);
                    destination.into_iter().flat_map({
                        let placed = placed.clone();
                        move |destination| placed.clone().filter(move |&source| source != destination).map(move |source| ((source, destination), [instance]))
                    })
                })
        }));
        let mut publications = named.machines.iter().map(|machine| (machine.id.clone(), Publications::default())).collect::<BTreeMap<_, _>>();
        let links = pairs
            .into_iter()
            .map(|((source, destination), names)| {
                let link = (|| {
                    let path = placement.path(source, destination).ok_or_else(|| Arc::new(ConnectivityError::Missing { source_machine: source.clone(), destination: destination.clone() }))?;
                    let same_vpc = attachments.get(source.name()).zip(attachments.get(destination.name())).is_some_and(|(left, right)| left.provider == right.provider && left.vpc == right.vpc);
                    let declared = named.networks.iter().find(|network| network.name == path.network);
                    if declared.is_none_or(|network| network.provider.is_some() && !same_vpc) {
                        return Err(Arc::new(ConnectivityError::Attachment { source_machine: source.clone(), destination: destination.clone(), network: path.network.clone() }));
                    }
                    let active = |machine: &Id<{ Kind::Machine }>| {
                        let interfaces = interfaces
                            .get(machine.name())
                            .ok_or_else(|| Arc::new(ConnectivityError::Unavailable { machine: machine.clone() }))?
                            .as_ref()
                            .map_err(|source| Arc::new(ConnectivityError::Interfaces { machine: machine.clone(), source: Arc::clone(source) }))?;
                        Ok::<_, Arc<ConnectivityError>>(interfaces.iter().flat_map(|interface| interface.addresses.iter().map(IpNet::addr)))
                    };
                    if !active(source)?.any(|ip| PrivatePath::accepts(path.source, ip)) {
                        return Err(Arc::new(ConnectivityError::Address { machine: source.clone(), subnet: path.source }));
                    }
                    path.address(active(destination)?).ok_or_else(|| Arc::new(ConnectivityError::Address { machine: destination.clone(), subnet: path.destination }))
                })();
                if let Ok(address) = link {
                    let host = publications.entry(destination.clone()).or_default();
                    names.into_iter().for_each(|instance| {
                        host.0.entry(instance.clone()).or_default().insert(address);
                    });
                }
                ((source.clone(), destination.clone()), link)
            })
            .collect();
        Self { instances, machines, links, publications }
    }

    pub(crate) fn publications(&self, machine: &Id<{ Kind::Machine }>) -> Option<&Publications> { self.publications.get(machine) }

    pub(crate) async fn values(
        &self,
        (machine, docker, project): (&Id<{ Kind::Machine }>, &Docker, &Project),
        document: &Document,
        placement: &Placement,
        record: &Record,
        ready: &BTreeSet<Name>,
        secrets: &BTreeMap<String, SecretString>,
        bound: NonZero<usize>,
    ) -> Bindings {
        let assigned = placement.processes.iter().filter(|run| run.on.iter().any(|(host, _)| host == machine)).map(|run| &run.process.app).collect::<BTreeSet<_>>();
        let proxy = placement.resources.instances.iter().find_map(|instance| match &instance.placed.form {
            Hosting::Machine { on, .. } if on == machine && instance.category == Category::ReverseProxy => Some(instance.name()),
            _ => None,
        });
        let stored = serving(record);
        let requested = document
            .apps
            .iter()
            .filter(|app| assigned.contains(&app.id))
            .map(|app| {
                let decision = (|| {
                    let mut hosts = BTreeMap::new();
                    let mut endpoints = BTreeSet::new();
                    for binding in bindings(app, &self.instances).map(|(_, _, binding)| binding) {
                        let Binding::Service(binding) = binding? else { continue };
                        let service = binding.instance.name();
                        let target = self.machines.get(service).ok_or_else(|| PlanError::Unrecorded { instance: service.clone() })?;
                        if machine == target {
                            continue;
                        }
                        let link = self
                            .links
                            .get(&(machine.clone(), target.clone()))
                            .ok_or_else(|| Arc::new(ConnectivityError::Missing { source_machine: machine.clone(), destination: target.clone() }))?
                            .as_ref()
                            .map_err(Arc::clone)?;
                        ready.contains(target.name()).then_some(()).ok_or_else(|| Arc::new(ConnectivityError::Unavailable { machine: target.clone() }))?;
                        let serving = stored.get(service).ok_or_else(|| PlanError::Unrecorded { instance: service.clone() })?;
                        for &port in ports(binding.instance.placed) {
                            let published =
                                serving.ports.get(&port).copied().ok_or_else(|| PlanError::Unported { ports: NEVec::new(zirbana_plan::connection::InstancePort { instance: service.clone(), port }) })?;
                            endpoints.insert(SocketAddr::new(*link, published.get()));
                        }
                        hosts.insert(service.clone(), *link);
                    }
                    Ok::<_, DeploymentError>((hosts, endpoints))
                })();
                (app, decision)
            })
            .collect::<Vec<_>>();
        let endpoints = requested.iter().filter_map(|(_, request)| request.as_ref().ok().map(|(_, endpoints)| endpoints)).flatten().copied().collect::<BTreeSet<_>>();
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
        .map_err(|source| Arc::new(ConnectivityError::Probe { machine: machine.clone(), source: Box::new(source) }));
        let (values, refused) = requested
            .into_iter()
            .map(|(app, requested)| {
                let determined = (|| {
                    let (hosts, endpoints) = requested?;
                    endpoints.iter().try_for_each(|&endpoint| match measured.as_ref().map_err(Arc::clone)?.get(&endpoint) {
                        Some(source) => Err(Arc::new(ConnectivityError::Connection { machine: machine.clone(), endpoint, source: Arc::clone(source) })),
                        None => Ok(()),
                    })?;
                    let bindings = connected(document, app, &self.instances, &stored, Access::Private { proxy, hosts: &hosts })?;
                    let settings = app
                        .settings
                        .iter()
                        .filter(|(_, setting)| matches!(setting, Setting::Secret))
                        .filter_map(|(key, _)| Some((VariableName::from(key), secrets.get(app_secret(&app.id, key).as_ref())?.clone())));
                    Ok::<_, DeploymentError>(bindings.into_iter().chain(settings).collect())
                })();
                determined.map(|values| (app.id.clone(), values)).map_err(|error| (app.id.clone(), error))
            })
            .partition_result();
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
                    let ports = &record.instances.get(*name)?.ports;
                    let addresses = self.0.get(*name)?;
                    Some(ports.values().map(|&port| (port, addresses.iter().copied())))
                })
                .flatten(),
        );
        for ((name, category), group) in owners.into_iter().zip(parts) {
            for row in group {
                let prior = observed
                    .containers
                    .iter()
                    .find(|held| held.name.as_deref().is_some_and(|held| held.trim_start_matches('/') == row.name))
                    .and_then(|held| held.host_config.as_ref()?.port_bindings.as_ref());
                let published = row
                    .body
                    .host_config
                    .iter_mut()
                    .filter_map(|host| host.port_bindings.as_mut())
                    .flat_map(|bindings| bindings.iter_mut())
                    .filter_map(|(port, bindings)| Some((port, bindings.as_mut()?)));
                let mut changed = false;
                for (container, bindings) in published {
                    let additional = bindings
                        .iter()
                        .filter_map(|binding| {
                            let port = binding.host_port.as_deref()?.parse::<NonZero<u16>>().ok()?;
                            let addresses = match category {
                                Category::ReverseProxy => proxied.get(&port),
                                _ => self.0.get(name),
                            }
                            .into_iter()
                            .flatten()
                            .copied();
                            let retained = prior
                                .and_then(|prior| prior.get(container))
                                .into_iter()
                                .flatten()
                                .flatten()
                                .filter_map(move |held| (held.host_port == binding.host_port).then_some(held.host_ip.as_deref())?.and_then(|ip| ip.parse().ok()).filter(|&ip| private(ip)));
                            Some(addresses.chain(retained).map(move |ip| (ip, port)))
                        })
                        .flatten()
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .map(|(ip, port)| PortBinding { host_ip: Some(ip.to_string()), host_port: Some(port.to_string()) })
                        .filter(|binding| !bindings.contains(binding))
                        .collect::<Vec<_>>();
                    changed |= !additional.is_empty();
                    bindings.extend(additional);
                }
                if changed {
                    let hash = config_hash(&row.body)?;
                    row.body.labels.get_or_insert_default().insert(zirbana_docker::project::Label::ConfigHash.to_string(), hash);
                }
            }
        }
        Ok(())
    }
}

fn private(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => address.is_private(),
        IpAddr::V6(address) => address.is_unique_local(),
    }
}
