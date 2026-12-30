use core::error::Error;
use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEVec, NonEmptyIterator};
use url::Host;
use zirbana::app::process::Ready;
use zirbana::cluster::Cluster;
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Segment};
use zirbana::route::Visibility;
use zirbana_certificates::{Certificate, Trust};
use zirbana_docker::{ContainerSpec, Docker, Project, SharedNetwork};
use zirbana_firewall::{Published, Source};
use zirbana_machine::commands::shell;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{CONTAINER_AUTHORITIES, DatabaseEndpoint, Endpoint, Servers, Serving};
use zirbana_placement::dependencies::Relation;
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_postgres::connection::{Pool, Tls};
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_reachability::networks::{self, Interface, Opening, Topology};
use zirbana_reachability::paths::{self, Audience, Binding, Caller, Listener, Namespace, Path, Reach, Server, Transport, Unreachable};
use zirbana_state::exchange::{Lease, Stage};

use self::hosts::reported;
use crate::changes::machine_address;
use crate::clusters::service_name;
use crate::host::ownership::{self, ServiceRole};
use crate::machines::hosts::Facts;
use crate::network::ingress::Entry;
use crate::plan::inventory::Inventory;
use crate::services::credentials;
use crate::state::Snapshot;
use crate::state::grants::{Backends, ServedObject};
use crate::state::record::{Location, Record};
use crate::state::replicas::Member;
use crate::state::work::routes::Publication;
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod callers;
pub(crate) mod filesystems;
pub(crate) mod hosts;
pub(crate) mod names;
pub(crate) mod private_routes;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROBES]

pub(crate) enum Probe<'run> {
    Container { docker: &'run Docker, project: &'run Project },
    Host(&'run zirbana_machine::Machine),
    Pod,
}

impl Probe<'_> {
    async fn unreached(&self, host: &Address, sockets: &BTreeSet<SocketAddr>) -> Result<BTreeMap<SocketAddr, String>, PathError> {
        const DIAL_ALL: &str = r#"within=$1; shift
for end; do
    { timeout "$within" bash -c 'exec 3<>"/dev/tcp/$1/$2"' bash "${end% *}" "${end##* }" 2>/dev/null || printf '%s\n' "$end"; } &
done
wait"#;
        let (within, unreported) = (Ready::within(), |source: Box<dyn Error + Send + Sync>| PathError::Unreported(host.clone(), source));
        match self {
            _ if sockets.is_empty() => Ok(BTreeMap::new()),
            Self::Pod => Ok(BTreeMap::new()),
            Self::Container { docker, project } => {
                let unreached = docker.unreachable(project, sockets, within.into()).await.map_err(|error| unreported(error.into()))?;
                Ok(unreached.into_iter().map(|(socket, error)| (socket, error.to_string())).collect())
            }
            Self::Host(machine) => {
                let dials = sockets.iter().map(|socket| (format!("{} {}", socket.ip(), socket.port()), *socket)).collect::<BTreeMap<_, _>>();
                let command = shell(DIAL_ALL).args(iter::once(within.seconds().to_string()).chain(dials.keys().cloned()));
                let printed = machine.exec(command).await.map_err(|error| unreported(error.into()))?;
                let silent = String::from_utf8_lossy(&printed);
                Ok(silent.lines().filter_map(|line| dials.get(line)).map(|socket| (*socket, format!("nothing answered within {} seconds", within.seconds()))).collect())
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PathError {
    #[error(transparent)]
    Apart(#[from] Box<Unreachable<Address>>),
    #[error("{0} did not report connections from its network")]
    Unreported(Address, #[source] Box<dyn Error + Send + Sync>),
    #[error("{host} could not reach {socket} from its network: {reason}")]
    Unreached { host: Address, socket: SocketAddr, reason: String },
}

impl From<PathError> for DeploymentError {
    fn from(error: PathError) -> Self { Self::foreign(FailureClass::Unavailable, error) }
}

// --- [CONNECTIVITY]

pub(crate) struct Connectivity<'run> {
    pub own: EnvironmentAddress,
    pub environment: &'run Environment,
    pub project: &'run Project,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub hosts: Topology<Address>,
}

impl<'run> Connectivity<'run> {
    pub(crate) fn new(
        (document, environment, project): (&'run Document, &'run Environment, &'run Project),
        (placement, state, inventory): (&'run Placement, &'run Snapshot, &'run Inventory),
        current: impl Fn(&Name) -> Option<&'run Facts>,
    ) -> Self {
        let own = EnvironmentAddress { backend: document.backend.clone(), environment: environment.id.clone() };
        let hosts = reported((document, environment), (inventory, Some(state)), current);
        Self { own, environment, project, placement, state, hosts: Topology::new(hosts.into_values()) }
    }

    // --- [SERVERS]

    const fn services(&self) -> &'run Record { &self.state.services }

    fn served(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = &'run Instance<Hosting>> {
        self.placement.resources.instances.iter().filter(move |instance| instance.hosting.runs_on(machine.name()))
    }

    fn interfaces(&self, machine: &Id<{ Kind::Machine }>) -> &[Interface<Address>] { self.hosts.host(&machine.into()).map_or_default(|host| host.interfaces.as_slice()) }

    pub(crate) fn addresses(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let is_shared = self.hosts.hosts().nth(1).is_some() || self.state.leases().next().is_some();
        self.interfaces(machine).iter().filter(|_| is_shared).filter_map(|interface| interface.attachment.address).collect()
    }

    pub(crate) fn unencrypted_addresses(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let encrypted = self.interfaces(machine).iter().filter(|interface| interface.network.is_encrypted()).filter_map(|interface| interface.attachment.address).collect::<BTreeSet<_>>();
        &self.addresses(machine) - &encrypted
    }

    pub(crate) fn egress(&self, machine: &Id<{ Kind::Machine }>) -> Option<&BTreeSet<IpNet>> { self.hosts.host(&machine.into())?.egress.as_ref() }

    pub(crate) fn ranges(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = IpNet> {
        let networks = self.interfaces(machine).iter().map(|interface| &interface.network);
        networks.flat_map(|network| network.prefixes.iter().chain(network.peers.values().flat_map(|peer| &peer.prefixes))).copied()
    }

    fn proxy(&self, on: &Id<{ Kind::Machine }>) -> Option<&'run Instance<Hosting>> { self.served(on).find(|instance| instance.category == ServiceKind::ReverseProxy) }

    pub(crate) fn tls_server<'instance>(&self, instance: &'instance Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> &'instance Instance<Hosting>
    where 'run: 'instance {
        self.proxy(on).filter(|_| interface(instance.category).is_proxied).unwrap_or(instance)
    }

    pub(crate) fn certified(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Address {
        let server = self.tls_server(instance, on);
        server.hosting.sole_machine().map_or_else(|| server.address().child(Segment::Machine(on.name().clone())), |_| server.address())
    }

    pub(crate) fn certificate(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<&'run Certificate> { self.state.certificate(&self.certified(instance, on)) }

    pub(crate) fn server_tls(&self, server: &Address, on: &Id<{ Kind::Machine }>) -> Option<(&'run Certificate, BTreeSet<IpNet>)> {
        let instance = self.placement.instance(server)?;
        let certificate = self.certificate(instance, on)?;
        let service = self.service(instance, on, self.issued_trust(instance, on).as_ref());
        let sockets = service.listeners.iter().flat_map(Listener::endpoints).filter_map(|(_, endpoint)| endpoint.socket).collect::<BTreeSet<_>>();
        let declared = self.declared_paths(instance, on, &service).flatten().filter(is_plain).flat_map(|path| path.route.sources());
        let lent = self.lent_paths(instance, on, users).into_iter().flatten().filter(is_plain).flat_map(|path| path.route.sources());
        let holding = self.plain_lent_paths(instance, on).into_iter().flat_map(|path| path.route.sources());
        let leads_here = |path: &Path<Address>| path.endpoints.values().filter_map(|endpoint| endpoint.socket.as_ref()).any(|socket| sockets.contains(socket));
        let given = self.state.caller_paths().map(|(.., path)| path).filter(|path| is_plain(path) && leads_here(path));
        Some((certificate, declared.chain(lent).chain(holding).chain(given.flat_map(|path| path.route.sources())).collect()))
    }

    fn issued_trust(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<paths::Trust> { self.certificate(instance, on).and_then(|_| self.state.authority()) }

    fn loaded_trust(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<paths::Trust> {
        let has_loaded = self.services().member(instance.name(), Some(on.name())).is_ok_and(|server| server.member.has_certificate);
        self.issued_trust(instance, on).filter(|_| has_loaded)
    }

    fn listener(
        &self,
        binding: Binding<EnvironmentAddress>,
        (instance, on): (&Instance<Hosting>, &Id<{ Kind::Machine }>),
        trust: Option<&paths::Trust>,
        named: impl Fn(&str) -> String,
    ) -> Option<Listener<EnvironmentAddress>> {
        let unassigned = BTreeMap::new();
        let published = self.services().member(instance.name(), Some(on.name())).map_or(&unassigned, |server| &server.member.ports);
        let listener = instance.listener(binding, self.proxy(on).map(Instance::name), published, named)?;
        let is_unencrypted = |address: Option<IpAddr>| address.is_some_and(|address| self.unencrypted_addresses(on).contains(&address));
        let is_open = matches!(&listener.binding, Binding::Address { address, .. } if is_unencrypted(address.address));
        match trust.filter(|_| is_open) {
            None => Some(listener),
            Some(trust) => {
                let tls_port = instance.hosting.engine().and_then(ServiceEngine::tls_port);
                let encrypted = |port: paths::Port| paths::Port { transport: Transport::Tls(trust.clone()), number: tls_port.map_or(port.number, |port| published.get(&port).copied()), ..port };
                let ports = listener.ports.into_nonempty_iter().map(|(name, port)| (name, encrypted(port)));
                Some(Listener { ports: ports.collect(), ..listener })
            }
        }
    }

    fn service(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, trust: Option<&paths::Trust>) -> Server<Address, EnvironmentAddress> {
        let addresses = self.interfaces(on).iter().map(|interface| Binding::Address { address: interface.attachment, admits: None });
        let local = [Binding::Loopback, Binding::Bridge { projects: [self.own.clone()].into() }];
        let listeners = local.into_iter().chain(addresses).filter_map(|binding| self.listener(binding, (instance, on), trust, str::to_owned));
        Server { host: Some(on.into()), listeners: listeners.collect() }
    }

    fn workloads(&self, Caller { host, namespace, .. }: &Caller<'_, Address, EnvironmentAddress>) -> impl Iterator<Item = (Address, paths::Endpoint)> {
        let resources = &self.placement.resources;
        let is_pod = matches!(namespace, Namespace::Pod { .. });
        let machine = Id::<{ Kind::Machine }>::try_from(*host).ok().filter(|_| !is_pod);
        let fronted = machine.as_ref().map_or_default(|on| self.placement.fronted(on));
        let proxy = machine.as_ref().and_then(|on| self.services().member(self.proxy(on)?.name(), Some(on.name())).ok());
        let fronts = fronted.iter().map(|&process| {
            let port = proxy.as_ref().and_then(|proxy| proxy.member.fronts.get(process)).copied();
            let hostname = proxy.as_ref().map_or_default(|proxy| proxy.name.to_string());
            (process.clone(), hostname, port, port)
        });
        let fronts = fronts.collect_vec();
        let processes = self.placement.processes.iter().filter(move |run| is_pod || run.on.hosts().any(|on| Address::from(on) == **host) && !fronted.contains(&&Address::from(&run.process)));
        let processes = processes.filter_map(move |run| {
            let hostname = if is_pod { service_name(&run.process) } else { run.process.hostname().to_string() };
            Some((Address::from(&run.process), hostname, Some(run.port?), run.published))
        });
        let containers = resources.containers.iter().filter(move |container| !is_pod && Address::from(&container.on) == **host);
        let containers = containers.filter_map(|container| Some((Address::from(&container.id), container.id.name().to_string(), Some(container.port?), None)));
        fronts.into_iter().chain(processes).chain(containers).map(move |(workload, hostname, port, published)| {
            let socket = match namespace {
                Namespace::Host => published.map(|port| (IpAddr::from([127, 0, 0, 1]), port).into()),
                Namespace::Container | Namespace::Pod { .. } => port.map(|port| paths::Socket { host: Host::Domain(hostname), port }),
            };
            (workload, paths::Endpoint { transport: Transport::Plain, server_name: None, socket })
        })
    }

    // --- [PATHS]

    pub(crate) fn paths(&self, caller: &Caller<'_, Address, EnvironmentAddress>, instance: &Instance<Hosting>) -> Result<NEVec<Path<Address>>, DeploymentError> {
        Ok(self.hosts.paths(caller, &self.answering(instance)?).map_err(PathError::from)?)
    }

    pub(crate) fn common(&self, on: &ComputeTarget, servers: impl IntoIterator<Item = &'run Instance<Hosting>>) -> Result<BTreeMap<Name, Path<Address>>, DeploymentError> {
        let position = self.position(on);
        servers.into_iter().map(|instance| Ok((instance.name().clone(), self.common_paths(&position, &self.answering(instance)?)?.first().first().clone()))).collect()
    }

    fn answering(&self, instance: &Instance<Hosting>) -> Result<Server<Address, EnvironmentAddress>, DeploymentError> {
        let on = self.state.writer_of(instance).ok_or_else(|| PlanError::unissued(instance.address(), IssuedValue::Endpoint))?;
        Ok(self.service(instance, on, self.loaded_trust(instance, on).as_ref()))
    }

    pub(crate) fn member_endpoints(
        &self,
        instance: &Instance<Hosting>,
        (from, namespace): (&Id<{ Kind::Machine }>, Namespace),
        to: &Id<{ Kind::Machine }>,
    ) -> Result<Vec<DatabaseEndpoint>, DeploymentError> {
        let from = Address::from(from);
        let caller = Caller { host: &from, namespace, project: &self.own };
        let trust = self.loaded_trust(instance, to);
        let paths = self.hosts.paths(&caller, &self.service(instance, to, trust.as_ref())).map_err(PathError::from)?;
        let encrypted = |path: &Path<Address>| {
            let trust = trust.as_ref()?;
            let endpoints = path.endpoints.iter().map(|(name, endpoint)| (name.clone(), paths::Endpoint { transport: Transport::Tls(trust.clone()), ..endpoint.clone() }));
            Some(endpoints.collect::<BTreeMap<_, _>>())
        };
        let offered = paths.iter().flat_map(|path| iter::once(path.endpoints.clone()).chain(encrypted(path)));
        Ok(offered.filter_map(|endpoints| Endpoint::new(instance.category, &endpoints)?.try_as_database()).collect())
    }

    pub(crate) async fn select(
        &self,
        caller: &Caller<'_, Address, EnvironmentAddress>,
        probe: &Probe<'_>,
        servers: impl IntoIterator<Item = &'run Instance<Hosting>>,
    ) -> Result<BTreeMap<Name, Path<Address>>, DeploymentError> {
        let is_away = |instance: &Instance<Hosting>| self.state.writer_of(instance).is_some_and(|on| !self.state.retains_work(on.name()));
        let (away, present): (Vec<_>, Vec<_>) = servers.into_iter().partition(|&instance| is_away(instance));
        let candidates = present.into_iter().map(|instance| Ok((instance.name().clone(), self.paths(caller, instance)?)));
        let unasked = away.into_iter().map(|instance| Ok((instance.name().clone(), self.paths(caller, instance)?.into_nonempty_iter().next().0)));
        let unasked = unasked.collect::<Result<Vec<_>, DeploymentError>>()?;
        let selected = select(caller.host, probe, candidates.collect::<Result<_, DeploymentError>>()?).await?;
        Ok(selected.into_iter().chain(unasked).collect())
    }

    pub(crate) fn servers(&self, caller: &Caller<'_, Address, EnvironmentAddress>, selected: &BTreeMap<Name, Path<Address>>, authorities: Option<String>) -> Servers<'run> {
        let endpoint = |instance: &Instance<Hosting>| match selected.get(instance.name()) {
            Some(path) => Endpoint::new(instance.category, &path.endpoints),
            None if self.state.admits(self.environment, &instance.address().child(Segment::Runtime), caller.host) => self.state.database_endpoint(instance).map(Endpoint::Database),
            None => None,
        };
        self.serving(caller, endpoint, authorities)
    }

    fn serving(&self, caller: &Caller<'_, Address, EnvironmentAddress>, endpoint: impl Fn(&Instance<Hosting>) -> Option<Endpoint>, authorities: Option<String>) -> Servers<'run> {
        let mut logins = credentials(self.services());
        let services = self.placement.resources.instances.iter().map(|instance| {
            let name = instance.name();
            (name.clone(), Serving { endpoint: self.routed(caller, instance).or_else(|| endpoint(instance)), credentials: logins.remove(name).unwrap_or_default() })
        });
        let authorities = authorities.map_or(Cow::Borrowed(CONTAINER_AUTHORITIES), Cow::Owned);
        let bundle = self.state.trust.as_ref().map(Trust::bundle);
        Servers { services: services.collect(), workloads: self.workloads(caller).collect(), bundle, authorities }
    }

    fn routed(&self, Caller { host, namespace, .. }: &Caller<'_, Address, EnvironmentAddress>, instance: &Instance<Hosting>) -> Option<Endpoint> {
        let on = Id::<{ Kind::Machine }>::try_from(*host).ok()?;
        let poolers = &self.services().instances.get(instance.name()).filter(|_| self.state.is_routed(instance))?.poolers;
        let pooler = poolers.get(&Location::from(Some(&on))).filter(|pooler| pooler.is_ready)?;
        let (host, port) = match namespace {
            Namespace::Host => (Host::Ipv4(Ipv4Addr::LOCALHOST), pooler.port),
            Namespace::Container => (Host::Domain(ServiceRole::Router.alias(instance.name())), POOLER_PORT),
            Namespace::Pod { .. } => return None,
        };
        Some(Endpoint::Database(DatabaseEndpoint { host, port, tls: Tls::Disabled, pool: Some(Pool::Routed) }))
    }

    pub(crate) fn planned(&self, caller: &Caller<'_, Address, EnvironmentAddress>, authorities: Option<String>) -> Servers<'run> {
        let beside = |instance: &Instance<Hosting>| {
            let path = self.paths(caller, instance).ok()?.into_nonempty_iter().next().0;
            Endpoint::new(instance.category, &path.endpoints).filter(|_| path.route.reach() == Reach::Machine && !self.state.is_routed(instance))
        };
        self.serving(caller, beside, authorities)
    }

    fn declared_paths(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, server: &Server<Address, EnvironmentAddress>) -> impl Iterator<Item = NEVec<Path<Address>>> {
        let positions = self.clients(instance).into_iter().flat_map(move |program| self.positions(&program)).chain(members(instance, on)).flatten();
        positions.filter_map(move |(host, namespace)| self.hosts.paths(&Caller { host: &host, namespace, project: &self.own }, server).ok())
    }

    pub(crate) fn is_exposed(&self, instance: &Instance<Hosting>) -> bool {
        let is_left = |on: &Id<{ Kind::Machine }>| self.declared_paths(instance, on, &self.service(instance, on, None)).any(|paths| leaves(&paths));
        instance.hosting.machines().any(|on| is_left(on) || self.lent_paths(instance, on, users).iter().any(leaves))
    }

    fn common_paths(&self, position: &NEVec<(Address, Namespace)>, server: &Server<Address, EnvironmentAddress>) -> Result<NEVec<NEVec<Path<Address>>>, PathError> {
        let callers = position.nonempty_iter().map(|(host, namespace)| Caller { host, namespace: *namespace, project: &self.own }).collect();
        Ok(self.hosts.common_paths(&callers, server)?)
    }

    pub(crate) fn backend_addresses(&self, place: &ComputeTarget, machine: &Id<{ Kind::Machine }>) -> Result<Option<Vec<IpAddr>>, PathError> {
        let server = self.reachable(machine, "backend", NonZero::<u16>::MIN, Audience::Callers);
        let paths = (place.try_as_machine_ref() != Some(machine)).then(|| self.common_paths(&self.position(place), &server)).transpose()?;
        Ok(paths.map(|paths| paths.iter().flatten().filter_map(|path| path.route.opening()).map(|opening| opening.address).collect()))
    }

    pub(crate) fn node_sockets(&self, place: &ComputeTarget, on: &Id<{ Kind::Cluster }>, nodes: &BTreeMap<String, BTreeSet<SocketAddr>>) -> Result<BTreeSet<SocketAddr>, PathError> {
        let members = self.cluster(on).into_iter().flat_map(Cluster::members).collect_vec();
        let sockets = nodes.iter().filter_map(|(node, sockets)| Some((node, sockets.first()?))).map(|(node, socket)| {
            let member = members.iter().find(|member| member.name().as_ref() == node);
            let addresses = member.map(|member| self.backend_addresses(place, member)).transpose()?.flatten().unwrap_or_default();
            Ok(SocketAddr::new(addresses.first().copied().unwrap_or_else(|| socket.ip()), socket.port()))
        });
        sockets.collect()
    }

    // --- [OPENINGS]

    pub(crate) fn published(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Published> {
        let services = self.served(machine).map(|instance| {
            let ports = self.services().member(instance.name(), Some(machine.name())).into_iter().flat_map(|server| server.member.ports.values().copied()).collect_vec();
            let clients = self.clients(instance).into_iter().filter(|program| !self.has_copies(program)).flat_map(|program| self.positions(&program)).chain(members(instance, machine)).collect_vec();
            (ports, &self.dialed_server(&clients, instance, machine) | &self.lent(instance, machine))
        });
        let entrance = self.entrance(machine).flat_map(|(server, port)| {
            let listening = self.interfaces(machine).iter().filter_map(|interface| Some((interface.attachment.address?, port)));
            rules(listening, self.hosts.visitors(&server))
        });
        self.guarded(machine, services.chain(self.file_openings(machine)), |caller| !self.has_copies(caller)).into_iter().chain(entrance).collect()
    }

    pub(crate) fn published_by(&self, process: &Address, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Published> {
        let positions = self.positions(process);
        let copies = |process: &Address| {
            let members = self.state.replicas.get(process).into_iter().flat_map(|replicas| replicas.members.values()).filter(|member| self.machines(&member.on).contains(&machine));
            let listening = |member: &Member, port: NonZero<u16>| self.listening(machine, ("copy", port), Audience::Callers, member.addresses.as_ref());
            members.flat_map(|member| member.ports.values().map(move |&port| (port, listening(member, port)))).collect_vec()
        };
        let callers = self.callers(process);
        let own = copies(process).into_iter().map(|(port, server)| (vec![port], self.dialed(&callers, &server))).collect_vec();
        let called = self.placement.dependencies.calls().filter(|(_, caller)| *caller == process).flat_map(|(called, _)| copies(called));
        let called = called.map(|(_, server)| (Vec::new(), self.dialed(&positions, &server)));
        let servers = self.served(machine).filter(|instance| self.clients(instance).contains(process));
        let servers = servers.map(|instance| (Vec::new(), self.dialed_server(&positions, instance, machine)));
        self.guarded(machine, own.into_iter().chain(called).chain(servers), |caller| caller == process)
    }

    pub(crate) fn reached(&self, process: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        let called = self.placement.dependencies.calls().filter(|(_, caller)| *caller == process).map(|(called, _)| called);
        let copies = iter::once(process).chain(called).filter_map(|process| self.state.replicas.get(process)).flat_map(|replicas| replicas.members.values());
        let servers = self.placement.resources.instances.iter().filter(|instance| self.clients(instance).contains(process)).flat_map(|instance| instance.hosting.machines().cloned());
        let installed = self.state.installed_rules(process).map(|(machine, _)| machine.clone());
        let copied = copies.flat_map(|member| {
            let members = member.on.try_as_cluster_ref().and_then(|cluster| self.cluster(cluster)).into_iter().flat_map(Cluster::members);
            member.on.try_as_machine_ref().into_iter().chain(members).cloned()
        });
        copied.chain(servers).chain(installed).collect()
    }

    pub(crate) fn openings(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Published> {
        let copies = self.state.replicas.keys().flat_map(|process| self.published_by(process, machine));
        self.published(machine).into_iter().chain(copies).collect()
    }

    fn guarded(
        &self,
        machine: &Id<{ Kind::Machine }>,
        servers: impl Iterator<Item = (Vec<NonZero<u16>>, BTreeSet<(Opening, NonZero<u16>)>)>,
        is_caller: impl Fn(&Address) -> bool,
    ) -> BTreeSet<Published> {
        let given = self.state.running_paths().filter(|(caller, ..)| is_caller(caller)).flat_map(|(.., path)| path.openings());
        let addresses = self.addresses(machine);
        let (ports, openings): (Vec<_>, Vec<_>) = servers.unzip();
        let listening = ports.into_iter().flatten().cartesian_product(&addresses).map(|(port, address)| (*address, port));
        rules(listening, openings.into_iter().flatten().chain(given).filter(|(opening, _)| addresses.contains(&opening.address)))
    }

    // --- [CALLERS]

    fn has_copies(&self, program: &Address) -> bool {
        self.state.replicas.contains_key(program) || self.placement.processes.iter().any(|run| !run.trigger.is_task() && Address::from(&run.process) == *program)
    }

    pub(crate) fn consumers(&self, instance: &Instance<Hosting>) -> BTreeSet<Id<{ Kind::Machine }>> {
        self.programs(instance).iter().flat_map(|program| self.targets(program)).filter_map(ComputeTarget::try_as_machine).collect()
    }

    pub(crate) fn routed_servers(&self, program: &Address) -> impl Iterator<Item = &'run Instance<Hosting>> {
        self.placement.resources.instances.iter().filter(move |instance| self.state.is_routed(instance) && self.programs(instance).contains(program))
    }

    fn programs(&self, instance: &Instance<Hosting>) -> BTreeSet<Address> {
        let sources = instance.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
        let programs = self.placement.dependencies.connections().filter(|(_, resource)| sources.contains(resource)).map(|(program, _)| program);
        let programs = programs.flat_map(|program| {
            let processes = self.placement.processes.iter().filter(move |run| Address::from(&run.process.app) == *program).map(|run| Address::from(&run.process));
            processes.chain((program.kind() != Kind::App).then(|| program.clone()))
        });
        programs.collect()
    }

    fn clients(&self, instance: &Instance<Hosting>) -> BTreeSet<Address> {
        let sources = instance.shares.iter().flat_map(Share::sources).collect::<BTreeSet<_>>();
        let sending = self.placement.dependencies.links().iter().filter(|link| link.relation == Relation::Uses && sources.contains(&link.to));
        let relays = sending.filter_map(|link| self.placement.relays.get(&link.from)).flatten().map(|on| machine_address(on.name(), Some(HostDuty::OutboxRelay.into())));
        self.programs(instance).into_iter().chain(relays).collect()
    }

    fn entrances(&self, workload: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        let is_routed = self.placement.is_routed(workload) || self.state.publication(workload).is_some_and(Publication::is_routed);
        let entered = self.state.entered().map(|(entrance, _)| entrance);
        self.placement.entrances.iter().cloned().chain(entered).filter(|_| is_routed).collect()
    }

    fn callers(&self, process: &Address) -> Vec<NEVec<(Address, Namespace)>> {
        let entrances = self.entrances(process).into_iter().map(|entrance| self.position(&entrance.into()));
        let callers = self.placement.dependencies.calls().filter(|(called, _)| *called == process).flat_map(|(_, caller)| self.positions(caller));
        let gateways = self.names(process).into_iter().filter(|(_, names)| !names.listeners.is_empty()).map(|(cluster, _)| self.position(&cluster.into()));
        entrances.chain(gateways).chain(callers).collect()
    }

    fn declared_targets(&self, program: &Address) -> BTreeSet<ComputeTarget> {
        let Resources { containers, daemons, .. } = &self.placement.resources;
        let placed = self
            .placement
            .processes
            .iter()
            .filter(|run| Address::from(&run.process) == *program)
            .flat_map(|run| run.on.hosts().cloned().map(ComputeTarget::from).chain(run.on.targets().map(|(target, _)| target)));
        let containers = containers.iter().filter(|container| Address::from(&container.id) == *program).map(|container| container.on.clone().into());
        let daemons = daemons.iter().filter(|daemon| Address::from(&daemon.id) == *program).map(|daemon| daemon.on.clone().into());
        let relays = self.environment.machines.iter().filter(|machine| machine_address(machine.id.name(), Some(HostDuty::OutboxRelay.into())) == *program).map(|machine| machine.id.clone().into());
        placed.chain(containers).chain(daemons).chain(relays).collect()
    }

    fn positions(&self, program: &Address) -> Vec<NEVec<(Address, Namespace)>> { self.targets(program).iter().map(|target| self.position(target)).collect() }

    fn targets(&self, program: &Address) -> BTreeSet<ComputeTarget> {
        let copies = self.state.replicas.get(program).into_iter().flat_map(|replicas| replicas.members.values()).map(|member| member.on.clone());
        self.declared_targets(program).into_iter().chain(copies).collect()
    }

    pub(crate) fn position(&self, target: &ComputeTarget) -> NEVec<(Address, Namespace)> {
        match target {
            ComputeTarget::Machine(machine) => NEVec::new((machine.into(), Namespace::Container)),
            ComputeTarget::Cluster(id) => match self.cluster(id).and_then(Cluster::k3s) {
                Some(k3s) => {
                    let pods = |member: &Id<{ Kind::Machine }>| (Address::from(member), Namespace::Pod { range: k3s.pods.into() });
                    let (first, others) = k3s.servers.split_first();
                    NEVec::from((pods(first), iter::chain(others, &k3s.agents).map(pods).collect()))
                }
                None => NEVec::new((id.into(), Namespace::Pod { range: Ipv4Net::default().into() })),
            },
        }
    }

    fn machines<'target>(&self, target: &'target ComputeTarget) -> Vec<&'target Id<{ Kind::Machine }>>
    where 'run: 'target {
        match target {
            ComputeTarget::Machine(machine) => vec![machine],
            ComputeTarget::Cluster(id) => self.cluster(id).into_iter().flat_map(Cluster::members).collect(),
        }
    }

    fn cluster(&self, id: &Id<{ Kind::Cluster }>) -> Option<&'run Cluster> {
        let applied = self.state.declared.iter().flat_map(|environment| &environment.clusters);
        iter::chain(&self.environment.clusters, applied).find(|cluster| cluster.id == *id)
    }

    fn dialed(&self, callers: &[NEVec<(Address, Namespace)>], server: &Server<Address, EnvironmentAddress>) -> BTreeSet<(Opening, NonZero<u16>)> {
        let paths = callers.iter().filter_map(|position| self.common_paths(position, server).ok());
        paths.flat_map(|paths| paths.first().iter().flat_map(Path::openings).collect_vec()).collect()
    }

    fn dialed_server(&self, callers: &[NEVec<(Address, Namespace)>], instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> BTreeSet<(Opening, NonZero<u16>)> {
        let forms = [self.loaded_trust(instance, on), self.issued_trust(instance, on)].into_iter().dedup();
        forms.flat_map(|trust| self.dialed(callers, &self.service(instance, on, trust.as_ref()))).collect()
    }

    fn entrance(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (Server<Address, EnvironmentAddress>, NonZero<u16>)> {
        let has_visitors = self.placement.entrances.contains(machine) && self.placement.routes.iter().any(|addressed| addressed.route.visibility == Visibility::Private);
        let open = [Entry::Private, Entry::PrivateTls].into_iter().filter(move |_| has_visitors);
        open.filter_map(move |entry| {
            let port = NonZero::new(entry.port())?;
            Some((self.reachable(machine, entry.into_str(), port, Audience::Networks), port))
        })
    }

    fn reachable(&self, machine: &Id<{ Kind::Machine }>, name: &str, port: NonZero<u16>, audience: Audience) -> Server<Address, EnvironmentAddress> {
        self.listening(machine, (name, port), audience, None)
    }

    fn listening(&self, machine: &Id<{ Kind::Machine }>, (name, port): (&str, NonZero<u16>), audience: Audience, bound: Option<&BTreeSet<IpAddr>>) -> Server<Address, EnvironmentAddress> {
        let ports = NEBTreeMap::new(name.to_owned(), paths::Port { transport: Transport::Plain, hostname: None, number: Some(port) });
        let interfaces = self.interfaces(machine).iter().filter(|interface| bound.zip(interface.attachment.address).is_none_or(|(bound, address)| bound.contains(&address)));
        let bindings = interfaces.map(|interface| Binding::Address { address: interface.attachment, admits: None });
        Server { host: Some(machine.into()), listeners: bindings.map(|binding| Listener { binding, audience, ports: ports.clone() }).collect() }
    }

    // --- [GRANTS]

    pub(crate) fn located(&self) -> BTreeMap<ComputeTarget, networks::Host<String>> {
        let keys = self.state.hosts.iter().map(|(machine, key)| (Address::from(machine), key.clone())).collect::<BTreeMap<_, _>>();
        let known = self.hosts.hosts().filter_map(|host| Some((ComputeTarget::try_from(&host.id).ok()?, host)));
        known
            .filter(|(target, host)| matches!(target, ComputeTarget::Cluster(_)) || keys.contains_key(&host.id))
            .map(|(target, host)| (target, host.clone().identified(|host| keys.get(&host).cloned().unwrap_or_else(|| format!("{}/{host}", self.own)))))
            .collect()
    }

    fn neighbors(&self, server: &Name, on: &Id<{ Kind::Machine }>) -> BTreeSet<EnvironmentAddress> {
        let key = self.state.hosts.get(on);
        self.state.leases_on(server).filter(|(_, lease)| lease.sources().any(|(_, host)| Some(&host.id) == key)).map(|(consumer, _)| consumer.clone()).collect()
    }

    pub(crate) fn lending(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, applied: &BTreeSet<Published>) -> Option<Server<String, EnvironmentAddress>> {
        let admitted = |listener: Listener<EnvironmentAddress>| match listener.binding {
            Binding::Address { address, .. } => {
                let rules = applied.iter().filter(|rule| Some(rule.address) == address.address && listener.ports.iter().any(|(_, port)| port.number == Some(rule.port)));
                let admits = rules.flat_map(|rule| rule.sources.iter().map(|source| source.range)).collect();
                Listener { binding: Binding::Address { address, admits: Some(admits) }, ..listener }
            }
            Binding::Loopback | Binding::Bridge { .. } | Binding::Internet { .. } => listener,
        };
        let addresses = self.interfaces(on).iter().map(|interface| Binding::Address { address: interface.attachment, admits: None });
        let bindings = [Binding::Loopback, Binding::Bridge { projects: self.neighbors(instance.name(), on) }].into_iter().chain(addresses);
        let trust = self.issued_trust(instance, on);
        let listeners = bindings.filter_map(|binding| self.listener(binding, (instance, on), trust.as_ref(), |alias| self.project.container_name(alias))).map(admitted);
        Some(Server { host: Some(self.state.hosts.get(on)?.clone()), listeners: listeners.collect() })
    }

    fn lent_paths(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, hosts_of: impl Fn(&Lease<Backends>) -> BTreeSet<&String>) -> Vec<NEVec<Path<String>>> {
        let Some(server) = self.lending(instance, on, &BTreeSet::new()) else { return Vec::new() };
        let leases = self.state.leases_on(instance.name()).collect_vec();
        let hosts = Topology::new(self.located().into_values().chain(leases.iter().flat_map(|(_, lease)| lease.hosts.values().cloned())));
        let callers = leases.iter().flat_map(|(project, lease)| hosts_of(lease).into_iter().map(move |host| Caller { host, namespace: Namespace::Container, project: *project }));
        callers.filter_map(|caller| hosts.paths(&caller, &server).ok()).collect()
    }

    fn lent(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> BTreeSet<(Opening, NonZero<u16>)> {
        let ports = self.services().member(instance.name(), Some(on.name())).map_or_default(|server| {
            let numbers = instance.hosting.engine().into_iter().flat_map(ServiceEngine::ports).filter_map(|port| server.member.ports.get(port));
            numbers.copied().collect_vec()
        });
        let former = self.certificate(instance, on).map_or_default(|_| self.plain_lent_paths(instance, on));
        let former = former.iter().filter_map(|path| path.route.opening()).cartesian_product(ports);
        self.lent_paths(instance, on, users).iter().flat_map(|paths| paths.first().openings().collect_vec()).chain(former).collect()
    }

    fn plain_lent_paths(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Vec<Path<String>> {
        let paths = self.lent_paths(instance, on, |lease| {
            let was_plain = |served: &ServedObject| *served.instance == *instance.name() && !served.has_certificate;
            let plain = lease.logins.iter().filter(|login| matches!(login.stage, Stage::Active(_)) && login.server.as_ref().is_some_and(was_plain));
            plain.flat_map(|login| lease.holders(login.generation)).map(|(_, host)| &host.id).collect()
        });
        paths.into_iter().flatten().collect()
    }

    // --- [NETWORKS]

    pub(crate) fn join<'part>(&self, machine: &Id<{ Kind::Machine }>, parts: &mut [NEVec<ContainerSpec>], owners: impl Iterator<Item = (&'part Name, ServiceKind)> + Clone) {
        let peers = |server: &Name| {
            let projects = self.neighbors(server, machine).into_iter().map(|consumer| ownership::project(&consumer.backend, consumer.environment.name()).name);
            projects.map(|peer| SharedNetwork { owner: self.project.name.clone(), peer }).collect_vec()
        };
        let fronted = owners.clone().filter(|(_, category)| interface(*category).is_proxied).flat_map(|(server, _)| peers(server)).unique().collect_vec();
        for ((server, category), row) in owners.zip(parts).flat_map(|(owner, group)| iter::repeat(owner).zip(group)) {
            let joined = match (category, interface(category).is_proxied) {
                (ServiceKind::ReverseProxy, _) => fronted.clone(),
                (_, true) => Vec::new(),
                (_, false) => peers(server),
            };
            *row = row.clone().sharing(joined);
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn rules(listening: impl IntoIterator<Item = (IpAddr, NonZero<u16>)>, openings: impl IntoIterator<Item = (Opening, NonZero<u16>)>) -> BTreeSet<Published> {
    let closed = listening.into_iter().map(|socket| (socket, BTreeSet::new()));
    let open = openings.into_iter().map(|(Opening { source, device, address }, port)| ((address, port), BTreeSet::from([Source { range: source, interface: device }])));
    grouped::<_, _, BTreeSet<_>>(closed.chain(open)).into_iter().map(|((address, port), sources)| Published { address, port, sources }).collect()
}

fn leaves<H>(paths: &NEVec<Path<H>>) -> bool { paths.iter().all(|path| path.route.reach() > Reach::Mesh) }

fn is_plain<H>(path: &Path<H>) -> bool { path.endpoints.values().any(|endpoint| endpoint.transport == Transport::Plain) }

fn users(lease: &Lease<Backends>) -> BTreeSet<&String> { lease.sources().map(|(_, host)| &host.id).collect() }

fn members(instance: &Instance<Hosting>, of: &Id<{ Kind::Machine }>) -> impl Iterator<Item = NEVec<(Address, Namespace)>> {
    instance.hosting.machines().filter(move |member| *member != of).map(|member| NEVec::new((member.into(), Namespace::Container)))
}

pub(crate) async fn select<K: Ord, H: Clone + Ord>(host: &Address, probe: &Probe<'_>, candidates: BTreeMap<K, NEVec<Path<H>>>) -> Result<BTreeMap<K, Path<H>>, PathError> {
    let candidates = candidates.into_iter().map(|(key, paths)| {
        let (first, others) = paths.split_first();
        let others = others.iter().filter(|other| other.can_replace(first)).cloned().collect::<Vec<_>>();
        (key, NEVec::from((first.clone(), others)))
    });
    let candidates = candidates.collect::<BTreeMap<_, _>>();
    let dialed = |path: &Path<H>| {
        let sockets = path.endpoints.values().filter(|_| path.route.reach() != Reach::Machine);
        sockets.filter_map(|endpoint| endpoint.socket.as_ref()?.address()).collect_vec()
    };
    let sockets = candidates.values().flatten().flat_map(dialed).collect::<BTreeSet<_>>();
    let unreached = probe.unreached(host, &sockets).await?;
    let selected = candidates.into_iter().map(|(key, paths)| {
        let answers = paths.into_nonempty_iter().map(|path| match dialed(&path).iter().find_map(|socket| unreached.get_key_value(socket)) {
            None => Ok(path),
            Some((&socket, reason)) => Err(PathError::Unreached { host: host.clone(), socket, reason: reason.clone() }),
        });
        Ok((key, answers.reduce(|first, next| first.or_else(|failure| next.map_err(|_| failure)))?))
    });
    selected.collect()
}
