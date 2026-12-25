use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::PortBinding;
use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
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
use zirbana_docker::{ContainerSpec, Docker, Project};
use zirbana_machine::MachineError;
use zirbana_machine::facts::network::Interface;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Routing, interface, ports};
use zirbana_placement::connection::{Access, Binding, Bindings, HostedEndpoint, ServiceEndpoint, Serving};
use zirbana_placement::network::{PathKind, PrivatePath, Routes, private_address};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Instance, InstancePlacement, ServicePlacement};

use crate::DeploymentError;
use crate::accounts::credentials::app_variable;
use crate::application::container::hostnames;
use crate::record::Record;
use crate::services::serving;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Connectivity {
    links: BTreeMap<(Id<{ Kind::Machine }>, Id<{ Kind::Machine }>), Result<NEVec<IpAddr>, Arc<PathError>>>,
    publications: BTreeMap<Id<{ Kind::Machine }>, Publications>,
}

pub(crate) struct Paths<'deployment> {
    pub environment: &'deployment Environment,
    pub placement: &'deployment Placement,
    pub routes: &'deployment Routes,
    pub interfaces: BTreeMap<&'deployment Name, &'deployment Result<Vec<Interface>, Arc<MachineError>>>,
    pub attachments: &'deployment BTreeMap<Name, NetworkAttachment>,
    pub peerings: &'deployment BTreeSet<(Name, Name)>,
}

#[derive(Default)]
pub(crate) struct Publications {
    bindings: BTreeMap<Name, BTreeSet<IpAddr>>,
    active: Option<BTreeSet<IpAddr>>,
}

#[derive(Debug, thiserror::Error)]
#[error("{machine} {reason}")]
pub struct PathError {
    machine: Id<{ Kind::Machine }>,
    reason: String,
    source: Option<Box<dyn Error + Send + Sync>>,
}

impl PathError {
    fn new(machine: &Id<{ Kind::Machine }>, reason: impl Into<String>) -> Arc<Self> { Arc::new(Self { machine: machine.clone(), reason: reason.into(), source: None }) }

    fn caused(machine: &Id<{ Kind::Machine }>, reason: impl Into<String>, source: impl Into<Box<dyn Error + Send + Sync>>) -> Arc<Self> {
        Arc::new(Self { machine: machine.clone(), reason: reason.into(), source: Some(source.into()) })
    }

    fn missing(source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Arc<Self> { Self::new(source, format!("has no private path to {destination}")) }
}

// --- [PATHS] ---------------------------------------------------------------------------

impl Paths<'_> {
    pub(crate) fn active(&self, machine: &Id<{ Kind::Machine }>) -> Result<impl Iterator<Item = IpAddr> + '_, Arc<PathError>> {
        let interfaces = self.interfaces.get(machine.name()).ok_or_else(|| PathError::new(machine, "is unavailable for private connectivity"))?;
        let interfaces = interfaces.as_ref().map_err(|source| PathError::caused(machine, "did not report its active interfaces", Arc::clone(source)))?;
        Ok(interfaces.iter().flat_map(Interface::routable_addresses))
    }

    pub(crate) fn between(&self, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Result<NEVec<IpAddr>, Arc<PathError>> {
        let paths = self.routes.between(source, destination).iter().map(|path| self.address(path, source, destination));
        let (addresses, failed): (Vec<_>, Vec<_>) = paths.partition_result();
        NEVec::try_from_vec(addresses.into_iter().unique().collect()).ok_or_else(|| failed.into_iter().next().unwrap_or_else(|| PathError::missing(source, destination)))
    }

    fn address(&self, path: &PrivatePath, source: &Id<{ Kind::Machine }>, destination: &Id<{ Kind::Machine }>) -> Result<IpAddr, Arc<PathError>> {
        let attached = |machine: &Id<{ Kind::Machine }>| self.attachments.get(machine.name());
        let shares = |other| attached(source).zip(attached(other)).is_some_and(|(left, right)| (left.provider, &left.network) == (right.provider, &right.network));
        let is_routed = match (&path.kind, self.environment.networks.iter().find(|network| Some(network.id.name()) == path.network.as_ref())) {
            (Some(PathKind::Overlay), _) => true,
            (_, None) => false,
            (None, Some(network)) => network.provider.is_none() || shares(destination),
            (Some(PathKind::Peering { destination_network }), Some(network)) => {
                let (local, peer) = (network.id.name(), destination_network);
                self.peerings.contains(&(local.min(peer).clone(), local.max(peer).clone()))
                    && attached(source).zip(attached(destination)).is_some_and(|(left, right)| left.provider == right.provider && left.network != right.network)
            }
            (Some(PathKind::Gateway { machine }), Some(network)) => {
                let is_gateway = |address: IpAddr| network.subnets.iter().any(|subnet| subnet.machines.contains(machine) && subnet.cidr.contains(&address));
                let forwards = shares(machine) && shares(destination) && attached(machine).is_some_and(|gateway| gateway.ip_forwarding);
                forwards && self.active(machine)?.any(|address| private_address(address) && address.is_ipv4() == path.source.addr().is_ipv4() && is_gateway(address))
            }
        };
        let unrouted = |network: &Name| PathError::new(source, format!("has a provider attachment that does not support the private path to {destination} on {network}"));
        is_routed.ok_or_else(|| path.network.as_ref().map_or_else(|| PathError::missing(source, destination), unrouted))?;
        let unseen = |machine, subnet| PathError::new(machine, format!("has no uniquely observed private address in {subnet}"));
        self.active(source)?.any(|address| path.accepts_source(address)).ok_or_else(|| unseen(source, path.source))?;
        path.address(self.active(destination)?).ok_or_else(|| unseen(destination, path.destination))
    }
}

// --- [CONNECTIONS] ---------------------------------------------------------------------

impl Connectivity {
    pub(crate) fn observe(document: &Document, paths: &Paths<'_>) -> Self {
        let connections = paths.placement.connections(&document.apps);
        let links = connections.keys().map(|&[source, destination]| ((source.clone(), destination.clone()), paths.between(source, destination))).collect::<BTreeMap<_, _>>();
        let reached = connections.iter().zip(links.values()).filter_map(|((&[_, destination], instances), link)| Some((destination, instances, link.as_ref().ok()?)));
        let bindings = reached.flat_map(|(destination, instances, addresses)| instances.iter().map(move |&instance| (destination, [(instance.clone(), addresses.iter().copied())])));
        let mut bindings = grouped::<_, _, Vec<_>>(bindings);
        let publications = paths.environment.machines.iter().map(|machine| {
            let active = paths.active(&machine.id).ok().map(|addresses| addresses.filter(|&ip| private_address(ip)).collect());
            (machine.id.clone(), Publications { bindings: grouped(bindings.remove(&machine.id).unwrap_or_default()), active })
        });
        let publications = publications.collect();
        Self { links, publications }
    }

    pub(crate) fn publications(&self, machine: &Id<{ Kind::Machine }>) -> Option<&Publications> { self.publications.get(machine) }

    pub(crate) async fn values(
        &self,
        (machine, docker, project): (&Id<{ Kind::Machine }>, &Docker, &Project),
        (document, placement, app): (&Document, &Placement, &App),
        (record, hosted): (&Record, &BTreeMap<&Name, &HostedEndpoint>),
        secrets: &BTreeMap<String, SecretString>,
        bound: NonZero<usize>,
    ) -> Result<(Vec<(VariableName, SecretString)>, BTreeMap<String, String>), DeploymentError> {
        let instances = &placement.resources.instances;
        let is_local = |instance: &&Instance<InstancePlacement>| instance.placed.machine() == Some(machine);
        let proxy = instances.iter().filter(is_local).find(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::name);
        let mut stored = serving(record);
        for (name, endpoint) in hosted {
            stored.get_mut(*name).into_iter().for_each(|service| service.endpoint = ServiceEndpoint::Hosted(endpoint));
        }
        let resolver = Bindings::new(instances);
        let services = resolver.resolve(app).filter_map(|(_, _, binding)| match binding {
            Ok(Binding::Process(_)) => None,
            Ok(Binding::Service(binding)) => self.candidates(machine, binding.instance, &stored).transpose(),
            Err(error) => Some(Err(error.into())),
        });
        let services = services.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let endpoints = services.values().flat_map(|(_, addresses)| addresses).flat_map(|(_, endpoints)| endpoints).copied().collect::<BTreeSet<_>>();
        let probing = (!endpoints.is_empty()).then(|| docker.reachable(project, &endpoints, bound, Ready::within().into()));
        let reached = OptionFuture::from(probing).await.transpose().map_err(|source| PathError::caused(machine, "did not report connections from its application network", source))?;
        let reached = reached.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let hosts = services.into_iter().map(|(service, (target, addresses))| {
            let failure = |listening: &[SocketAddr]| listening.iter().find_map(|endpoint| Some((*endpoint, reached.get(endpoint)?.as_ref().err()?)));
            let refused = || {
                addresses
                    .iter()
                    .find_map(|(_, listening)| failure(listening))
                    .map(|(endpoint, source)| PathError::caused(machine, format!("could not reach {endpoint} from its application network"), source.to_string()))
            };
            let open = addresses.iter().find(|(_, listening)| failure(listening).is_none()).map(|(address, _)| *address);
            open.map(|address| (service.clone(), address)).ok_or_else(|| refused().unwrap_or_else(|| PathError::missing(machine, target)))
        });
        let hosts = hosts.collect::<Result<_, _>>()?;
        let single = placement.runs_on(machine).filter(|(_, copies)| *copies == NonZero::<usize>::MIN);
        let names = hostnames(project, single.map(|(run, copies)| (&run.process, Some(copies))));
        let bindings = resolver.connect(document, app, &stored, Access::Private { proxy, hosts: &hosts }, &names)?;
        let secret = app.settings.iter().filter(|(_, setting)| matches!(setting, Setting::Secret {}));
        let settings = secret.filter_map(|(key, _)| Some((VariableName::from(key), secrets.get(app_variable(&app.id, key).as_ref())?.clone())));
        Ok((bindings.into_iter().chain(settings).collect(), resolver.authorities(app, &stored)))
    }

    #[expect(clippy::type_complexity, reason = "One service maps its machine and each candidate address to the endpoints there")]
    fn candidates<'placed>(
        &self,
        machine: &Id<{ Kind::Machine }>,
        instance: &'placed Instance<InstancePlacement>,
        stored: &BTreeMap<Name, Serving<'_>>,
    ) -> Result<Option<(Name, (&'placed Id<{ Kind::Machine }>, Vec<(IpAddr, Vec<SocketAddr>)>))>, DeploymentError> {
        let service = instance.name();
        let published = match (instance.placed.machine(), stored.get(service).map(|serving| &serving.endpoint)) {
            (None, Some(ServiceEndpoint::Hosted(_))) => return Ok(None),
            (Some(target), _) if target == machine => return Ok(None),
            (Some(target), Some(ServiceEndpoint::Machine(published))) => Some((target, published)),
            _ => None,
        };
        let (target, published) = published.ok_or_else(|| PlanError::unrecorded(service))?;
        let link = self.links.get(&(machine.clone(), target.clone())).ok_or_else(|| PathError::missing(machine, target))?.as_ref().map_err(Arc::clone)?;
        let listening = instance.placed.engine().map_or_default(ports).iter().map(|&port| published.get(&port).copied().ok_or_else(|| PlanError::unpublished(service, &[port])));
        let listening = listening.collect::<Result<Vec<_>, _>>()?;
        let addresses = link.iter().map(|&address| (address, listening.iter().map(|port| SocketAddr::new(address, port.get())).collect())).collect();
        Ok(Some((service.clone(), (target, addresses))))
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
