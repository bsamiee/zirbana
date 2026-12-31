use core::error::Error;
use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::Deref;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEVec, NonEmptyIterator};
use url::Host;
use zirbana::app::process::Ready;
use zirbana::cluster::Cluster;
use zirbana::daemon::HostDuty;
use zirbana::declaration::Lookup;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Segment};
use zirbana::route::Visibility;
use zirbana_certificates::{Certificate, Trust};
use zirbana_docker::{ProjectClient, SharedNetwork};
use zirbana_firewall::Source;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{CONTAINER_AUTHORITIES, DatabaseEndpoint, Endpoint, Servers, Serving};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_postgres::connection::{Pool, Tls};
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_reachability::networks::{self, Interface, Opening, Reach, Topology};
use zirbana_reachability::paths::{self, Binding, Caller, Listener, Namespace, Path, Server, Transport, Unanswered, Unreachable};
use zirbana_state::exchange::Stage;

use self::hosts::Reports;
use crate::clusters::service_name;
use crate::host::ownership::{self, ServiceRole};
use crate::network::ingress::Entry;
use crate::operator::Operator;
use crate::services::credentials;
use crate::state::Snapshot;
use crate::state::grants::ServedObject;
use crate::state::record::{Location, Record};
use crate::state::work::routes::Publication;
use crate::state::work::steps::StepKind;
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
    Container(&'run ProjectClient),
    Host(&'run zirbana_machine::Machine),
    Pod,
}

impl Probe<'_> {
    pub(crate) async fn select<K: Ord, H>(&self, from: &Address, candidates: BTreeMap<K, NEVec<Path<H>>>) -> Result<BTreeMap<K, Path<H>>, DeploymentError> {
        let within = Duration::from(Ready::within());
        let dial = async |sockets: BTreeSet<SocketAddr>| {
            let silent = match self {
                Self::Container(docker) => reasons(docker.unreachable(&sockets, within).await?),
                Self::Host(machine) => reasons(machine.unreachable(&sockets, within).await?),
                Self::Pod => BTreeMap::new(),
            };
            Ok::<_, DeploymentError>(silent)
        };
        paths::select(candidates, dial).await.map_err(|error| error.at(from.clone()))
    }
}

impl From<Unanswered> for DeploymentError {
    fn from(error: Unanswered) -> Self { Self::foreign(FailureClass::Unavailable, error) }
}

impl From<Unreachable> for DeploymentError {
    fn from(error: Unreachable) -> Self { Self::foreign(FailureClass::Unavailable, error) }
}

// --- [CONNECTIVITY]

#[derive(Debug, Clone)]
pub(crate) struct Position {
    pub host: Address,
    pub namespace: Namespace,
}

pub(crate) struct Connectivity<'run> {
    operator: &'run Operator<'run>,
    own: EnvironmentAddress,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub hosts: Topology<Address>,
}

impl<'run> Deref for Connectivity<'run> {
    type Target = Operator<'run>;

    fn deref(&self) -> &Operator<'run> { self.operator }
}

impl Operator<'_> {
    pub(crate) fn connectivity<'run>(&'run self, placement: &'run Placement, state: &'run Snapshot, reports: Reports<'run>) -> Connectivity<'run> {
        let hosts = self.reported_hosts(reports, Some(state));
        Connectivity { operator: self, own: self.own_address(), placement, state, hosts: Topology::new(hosts.into_values()) }
    }

    pub(super) fn own_address(&self) -> EnvironmentAddress { EnvironmentAddress { backend: self.document.backend.clone(), environment: self.environment.id.clone() } }
}

impl<'run> Connectivity<'run> {
    pub(crate) fn with_state<'other>(&self, state: &'other Snapshot) -> Connectivity<'other>
    where 'run: 'other {
        Connectivity { operator: self.operator, own: self.own.clone(), placement: self.placement, state, hosts: self.hosts.clone() }
    }

    // --- [HOSTS]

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

    // --- [CERTIFICATES]

    const fn services(&self) -> &'run Record { &self.state.services }

    fn served(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = &'run Instance<Hosting>> {
        self.placement.resources.instances.iter().filter(move |instance| instance.hosting.runs_on(machine.name()))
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

    fn trusts(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> [Option<paths::Trust>; 2] {
        let issued = self.certificate(instance, on).and_then(|_| self.state.authority());
        let has_loaded = self.services().member(instance.name(), Some(on.name())).is_ok_and(|server| server.member.has_certificate);
        [issued.clone().filter(|_| has_loaded), issued]
    }

    pub(crate) fn server_tls(&self, server: &Address, on: &Id<{ Kind::Machine }>) -> Option<(&'run Certificate, BTreeSet<IpNet>)> {
        let instance = self.placement.instance(server)?;
        let (certificate, [_, issued]) = (self.certificate(instance, on)?, self.trusts(instance, on));
        let (addresses, ports) = (self.addresses(on), self.listening_ports(instance, on));
        let leads_here = |path: &&Path<Address>| path.openings().any(|(opening, port)| addresses.contains(&opening.address) && ports.values().contains(&port));
        let given = self.state.caller_paths().map(|(.., path)| path).filter(leads_here).cloned();
        let own = self.dialed(instance, on, issued.as_ref(), |_| true).into_iter().chain(given).filter(is_plain).filter_map(|path| path.route.from);
        let lent = self.lent_paths(instance, on).into_iter().filter(is_plain).filter_map(|path| path.route.from);
        Some((certificate, own.chain(lent).flatten().collect()))
    }

    // --- [SERVERS]

    fn listening_ports(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> &'run BTreeMap<NonZero<u16>, NonZero<u16>> {
        self.services().member(instance.name(), Some(on.name())).map_or(const { &BTreeMap::new() }, |server| &server.member.ports)
    }

    fn listeners(
        &self,
        instance: &Instance<Hosting>,
        on: &Id<{ Kind::Machine }>,
        trust: Option<&paths::Trust>,
        projects: BTreeSet<EnvironmentAddress>,
        named: impl Fn(&str) -> String,
    ) -> impl Iterator<Item = Listener<EnvironmentAddress>> {
        let (published, proxy, unencrypted) = (self.listening_ports(instance, on), self.proxy(on).map(Instance::name), self.unencrypted_addresses(on));
        let tls_port = instance.hosting.engine().and_then(ServiceEngine::tls_port);
        let bindings = [Binding::Loopback, Binding::Bridge { projects }].into_iter().chain(self.interfaces(on).iter().map(Binding::from));
        bindings.filter_map(move |binding| {
            let is_open = matches!(&binding, Binding::Address { address, .. } if address.address.is_some_and(|address| unencrypted.contains(&address)));
            let listener = instance.listener(binding, proxy, published, &named)?;
            let Some(trust) = trust.filter(|_| is_open) else { return Some(listener) };
            let encrypted = |port: paths::Port| paths::Port { transport: Transport::Tls(trust.clone()), number: tls_port.map_or(port.number, |port| published.get(&port).copied()), ..port };
            Some(Listener { ports: listener.ports.into_nonempty_iter().map(|(name, port)| (name, encrypted(port))).collect(), ..listener })
        })
    }

    fn service(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, trust: Option<&paths::Trust>) -> Server<Address, EnvironmentAddress> {
        Server { host: Some(on.into()), listeners: self.listeners(instance, on, trust, [self.own.clone()].into(), str::to_owned).collect() }
    }

    fn answering(&self, instance: &Instance<Hosting>) -> Result<Server<Address, EnvironmentAddress>, DeploymentError> {
        let on = self.state.writer_of(instance).ok_or_else(|| PlanError::unissued(instance.address(), IssuedValue::Endpoint))?;
        let [loaded, _] = self.trusts(instance, on);
        Ok(self.service(instance, on, loaded.as_ref()))
    }

    fn listening(&self, machine: &Id<{ Kind::Machine }>, name: &str, port: NonZero<u16>, bound: Option<&BTreeSet<IpAddr>>) -> Server<Address, EnvironmentAddress> {
        let ports = NEBTreeMap::new(name.to_owned(), paths::Port { transport: Transport::Plain, hostname: None, number: Some(port) });
        let interfaces = self.interfaces(machine).iter().filter(|interface| bound.zip(interface.attachment.address).is_none_or(|(bound, address)| bound.contains(&address)));
        Server::listening(Some(machine.into()), interfaces.map(Binding::from), &ports)
    }

    // --- [CONNECTIONS]

    pub(crate) async fn select(&self, from: &NEVec<Position>, probe: &Probe<'_>, servers: impl IntoIterator<Item = &'run Instance<Hosting>>) -> Result<BTreeMap<Name, Path<Address>>, DeploymentError> {
        let is_away = |instance: &Instance<Hosting>| self.state.writer_of(instance).is_some_and(|on| !self.state.retains_work(on.name()));
        let candidates = servers.into_iter().map(|instance| Ok((instance, self.paths(from, instance)?))).collect::<Result<Vec<_>, DeploymentError>>()?;
        let (away, present): (BTreeMap<_, _>, BTreeMap<_, _>) = candidates.into_iter().partition_map(|(instance, paths)| {
            let name = instance.name().clone();
            if is_away(instance) { Either::Left((name, first(paths))) } else { Either::Right((name, paths)) }
        });
        Ok(probe.select(&from.first().host, present).await?.into_iter().chain(away).collect())
    }

    pub(crate) fn servers(&self, caller: &Position, selected: &BTreeMap<Name, Path<Address>>, authorities: Option<String>) -> Servers<'run> {
        let endpoint = |instance: &Instance<Hosting>| match selected.get(instance.name()) {
            Some(path) => Endpoint::new(instance.category, &path.endpoints),
            None if self.state.admits(self.environment, &instance.address().child(Segment::Runtime), &caller.host) => self.state.database_endpoint(instance).map(Endpoint::Database),
            None => None,
        };
        self.serving(caller, endpoint, authorities)
    }

    pub(crate) fn planned(&self, caller: Position, authorities: Option<String>) -> Servers<'run> {
        let from = NEVec::new(caller);
        let beside = |instance: &Instance<Hosting>| {
            let path = first(self.paths(&from, instance).ok()?);
            Endpoint::new(instance.category, &path.endpoints).filter(|_| path.route.reach() == Reach::Machine && !self.state.is_routed(instance))
        };
        self.serving(from.first(), beside, authorities)
    }

    fn serving(&self, caller: &Position, endpoint: impl Fn(&Instance<Hosting>) -> Option<Endpoint>, authorities: Option<String>) -> Servers<'run> {
        let mut logins = credentials(self.services());
        let services = self.placement.resources.instances.iter().map(|instance| {
            let name = instance.name();
            (name.clone(), Serving { endpoint: self.routed(caller, instance).or_else(|| endpoint(instance)), credentials: logins.remove(name).unwrap_or_default() })
        });
        let authorities = authorities.map_or(Cow::Borrowed(CONTAINER_AUTHORITIES), Cow::Owned);
        let bundle = self.state.trust.as_ref().map(Trust::bundle);
        Servers { services: services.collect(), workloads: self.workloads(caller), bundle, authorities }
    }

    fn routed(&self, caller: &Position, instance: &Instance<Hosting>) -> Option<Endpoint> {
        let on = Id::<{ Kind::Machine }>::try_from(&caller.host).ok()?;
        let poolers = &self.services().instances.get(instance.name()).filter(|_| self.state.is_routed(instance))?.poolers;
        let pooler = poolers.get(&Location::from(Some(&on))).filter(|pooler| pooler.is_ready)?;
        let (host, port) = match caller.namespace {
            Namespace::Host => (Host::Ipv4(Ipv4Addr::LOCALHOST), pooler.port),
            Namespace::Container => (Host::Domain(ServiceRole::Router.alias(instance.name())), POOLER_PORT),
            Namespace::Pod { .. } => return None,
        };
        Some(Endpoint::Database(DatabaseEndpoint { host, port, tls: Tls::Disabled, pool: Some(Pool::Routed) }))
    }

    fn workloads(&self, Position { host, namespace }: &Position) -> BTreeMap<Address, paths::Endpoint> {
        let is_pod = matches!(namespace, Namespace::Pod { .. });
        let machine = Id::<{ Kind::Machine }>::try_from(host).ok().filter(|_| !is_pod);
        let fronted = machine.as_ref().map_or_default(|on| self.placement.fronted(on));
        let proxy = machine.as_ref().and_then(|on| self.services().member(self.proxy(on)?.name(), Some(on.name())).ok());
        let processes = self.placement.processes.iter().filter_map(|run| {
            let process = run.address();
            match &proxy {
                _ if is_pod => Some((process, service_name(&run.process), Some(run.port?), run.published)),
                proxy if fronted.contains(&process) => {
                    let port = proxy.as_ref().and_then(|proxy| proxy.member.fronts.get(&process)).copied();
                    Some((process, proxy.as_ref().map_or_default(|proxy| proxy.name.to_string()), port, port))
                }
                _ => run.on.machines().any(|on| Some(on) == machine.as_ref()).then_some((process, run.process.hostname().to_string(), Some(run.port?), run.published)),
            }
        });
        let containers = self.placement.resources.containers.iter().filter(|container| Some(&container.on) == machine.as_ref());
        let containers = containers.filter_map(|container| Some((Address::from(&container.id), container.id.name().to_string(), Some(container.port?), None)));
        let workloads = processes.chain(containers).map(|(workload, hostname, port, published)| {
            let socket = match namespace {
                Namespace::Host => published.map(|port| (IpAddr::from([127, 0, 0, 1]), port).into()),
                Namespace::Container | Namespace::Pod { .. } => port.map(|port| paths::Socket { host: Host::Domain(hostname), port }),
            };
            (workload, paths::Endpoint { transport: Transport::Plain, server_name: None, socket })
        });
        workloads.collect()
    }

    // --- [PATHS]

    fn ways(&self, Position { host, namespace }: &Position, server: &Server<Address, EnvironmentAddress>) -> Result<NEVec<Path<Address>>, Unreachable> {
        self.hosts.paths(&Caller { host, namespace: *namespace, project: &self.own }, server)
    }

    fn common_paths(&self, from: &NEVec<Position>, server: &Server<Address, EnvironmentAddress>) -> Result<NEVec<NEVec<Path<Address>>>, Unreachable> {
        let callers = from.nonempty_iter().map(|Position { host, namespace }| Caller { host, namespace: *namespace, project: &self.own }).collect();
        self.hosts.common_paths(&callers, server)
    }

    fn first_paths(&self, from: &ComputeTarget, server: &Server<Address, EnvironmentAddress>) -> Vec<Path<Address>> {
        self.common_paths(&self.position(from), server).ok().map(first).into_iter().flatten().collect()
    }

    pub(crate) fn paths(&self, from: &NEVec<Position>, instance: &Instance<Hosting>) -> Result<NEVec<Path<Address>>, DeploymentError> {
        Ok(self.common_paths(from, &self.answering(instance)?)?.into_nonempty_iter().map(first).collect())
    }

    pub(crate) fn member_endpoints(&self, instance: &Instance<Hosting>, from: &Position, to: &Id<{ Kind::Machine }>) -> Result<Vec<DatabaseEndpoint>, DeploymentError> {
        let [loaded, _] = self.trusts(instance, to);
        let paths = self.ways(from, &self.service(instance, to, loaded.as_ref()))?;
        let encrypted = |path: &Path<Address>| {
            let transport = Transport::Tls(loaded.clone()?);
            Some(path.endpoints.iter().map(|(name, endpoint)| (name.clone(), paths::Endpoint { transport: transport.clone(), ..endpoint.clone() })).collect::<BTreeMap<_, _>>())
        };
        let offered = paths.iter().flat_map(|path| iter::once(path.endpoints.clone()).chain(encrypted(path)));
        Ok(offered.filter_map(|endpoints| Endpoint::new(instance.category, &endpoints)?.try_as_database()).collect())
    }

    fn dialed(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, trust: Option<&paths::Trust>, includes: impl Fn(&Address) -> bool) -> Vec<Path<Address>> {
        let server = self.service(instance, on, trust);
        let programs = self.clients(instance).into_iter().filter(|program| includes(program)).flat_map(|program| self.targets(&program));
        let standbys = instance.hosting.machines().filter(|member| *member != on && includes(&instance.address())).cloned().map(ComputeTarget::from);
        programs.chain(standbys).unique().flat_map(|from| self.first_paths(&from, &server)).collect()
    }

    pub(crate) fn is_exposed(&self, instance: &Instance<Hosting>) -> bool {
        let is_reached = |on: &Id<{ Kind::Machine }>| self.dialed(instance, on, None, |_| true).iter().any(leaves) || self.lent_paths(instance, on).iter().any(leaves);
        instance.hosting.machines().any(is_reached)
    }

    pub(crate) fn backend_addresses(&self, place: &ComputeTarget, machine: &Id<{ Kind::Machine }>) -> Result<Option<Vec<IpAddr>>, DeploymentError> {
        let server = self.listening(machine, "backend", NonZero::<u16>::MIN, None);
        let paths = (place.try_as_machine_ref() != Some(machine)).then(|| self.common_paths(&self.position(place), &server)).transpose()?;
        Ok(paths.map(|paths| paths.iter().flatten().filter_map(|path| path.route.opening()).map(|opening| opening.address).collect()))
    }

    pub(crate) fn node_sockets(&self, place: &ComputeTarget, on: &Id<{ Kind::Cluster }>, nodes: &BTreeMap<String, BTreeSet<SocketAddr>>) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
        let members = self.cluster(on).into_iter().flat_map(Cluster::members).collect_vec();
        let sockets = nodes.iter().filter_map(|(node, sockets)| Some((node, sockets.first()?))).map(|(node, socket)| {
            let member = members.iter().find(|member| member.name().as_ref() == node);
            let addresses = member.map(|member| self.backend_addresses(place, member)).transpose()?.flatten().unwrap_or_default();
            Ok(SocketAddr::new(addresses.first().copied().unwrap_or_else(|| socket.ip()), socket.port()))
        });
        sockets.collect()
    }

    // --- [OPENINGS]

    pub(crate) fn published(&self, machine: &Id<{ Kind::Machine }>) -> BTreeMap<SocketAddr, BTreeSet<Source>> {
        let servers = self.served(machine).map(|instance| {
            let called = self.opened(instance, machine, |caller| !self.has_copies(caller));
            (self.listening_ports(instance, machine).values().copied().collect(), called.chain(openings(&self.lent_paths(instance, machine))).collect())
        });
        let guarded = self.guarded(machine, servers.chain(self.file_openings(machine)), |caller| !self.has_copies(caller));
        grouped(guarded.into_iter().chain(self.entrance(machine)))
    }

    pub(crate) fn published_by(&self, process: &Address, machine: &Id<{ Kind::Machine }>) -> BTreeMap<SocketAddr, BTreeSet<Source>> {
        let (targets, callers, beside) = (self.targets(process), self.callers(process), ComputeTarget::from(machine.clone()));
        let called = self.placement.dependencies.called_by(process).into_iter().map(|called| (called, &targets));
        let copies = iter::once((process, &callers)).chain(called).flat_map(|(workload, from)| {
            let members = self.state.replicas.get(workload).into_iter().flat_map(|replicas| replicas.members.values()).filter(|member| self.machines(&member.on).contains(&machine));
            members.flat_map(move |member| member.ports.values().map(move |&port| (workload, from, member, port)))
        });
        let copies = copies.collect_vec();
        let opened = copies.iter().map(|&(workload, from, member, port)| {
            let copy = self.listening(machine, "copy", port, member.addresses.as_ref());
            let opened = from.iter().flat_map(|from| openings(&self.first_paths(from, &copy))).collect::<BTreeSet<_>>();
            ((workload == process).then_some(port).into_iter().collect::<Vec<_>>(), opened)
        });
        let servers = self.served(machine).map(|instance| (Vec::new(), self.opened(instance, machine, |caller| caller == process).collect()));
        let node_ports = copies.iter().filter(|(_, from, member, _)| from.contains(&beside) && member.on.try_as_cluster_ref().is_some()).flat_map(|&(.., port)| bridged(port));
        grouped(self.guarded(machine, opened.chain(servers), |caller| caller == process).into_iter().chain(node_ports))
    }

    pub(crate) fn openings(&self, machine: &Id<{ Kind::Machine }>) -> BTreeMap<SocketAddr, BTreeSet<Source>> {
        let copies = self.state.replicas.keys().flat_map(|process| self.published_by(process, machine));
        grouped(self.published(machine).into_iter().chain(copies))
    }

    pub(crate) fn reached(&self, process: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        let called = self.placement.dependencies.called_by(process).into_iter().chain([process]).filter_map(|process| self.state.replicas.get(process));
        let copies = called.flat_map(|replicas| replicas.members.values()).flat_map(|member| self.machines(&member.on));
        let servers = self.placement.resources.instances.iter().filter(|instance| self.clients(instance).contains(process)).flat_map(|instance| instance.hosting.machines());
        copies.chain(servers).chain(self.state.installed_rules(process).map(|(machine, _)| machine)).cloned().collect()
    }

    fn guarded(
        &self,
        machine: &Id<{ Kind::Machine }>,
        servers: impl Iterator<Item = (Vec<NonZero<u16>>, BTreeSet<(Opening, NonZero<u16>)>)>,
        is_caller: impl Fn(&Address) -> bool,
    ) -> BTreeMap<SocketAddr, BTreeSet<Source>> {
        let given = self.state.running_paths().filter(|(caller, ..)| is_caller(caller)).flat_map(|(.., path)| path.openings());
        let addresses = self.addresses(machine);
        let (ports, openings): (Vec<_>, Vec<_>) = servers.unzip();
        let listening = ports.into_iter().flatten().cartesian_product(&addresses).map(|(port, address)| (*address, port));
        rules(listening, openings.into_iter().flatten().chain(given).filter(|(opening, _)| addresses.contains(&opening.address)))
    }

    fn entrance(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = (SocketAddr, BTreeSet<Source>)> {
        let has_visitors = self.placement.entrances.contains(machine) && self.placement.routes.iter().any(|addressed| addressed.route.visibility == Visibility::Private);
        let open = [Entry::Private, Entry::PrivateTls].into_iter().filter(move |_| has_visitors).filter_map(|entry| NonZero::new(entry.port()));
        open.flat_map(move |port| {
            let interfaces = self.interfaces(machine).iter();
            rules(interfaces.clone().filter_map(|interface| Some((interface.attachment.address?, port))), interfaces.flat_map(Interface::visitors).map(|opening| (opening, port)))
        })
    }

    fn opened(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, includes: impl Fn(&Address) -> bool) -> impl Iterator<Item = (Opening, NonZero<u16>)> {
        self.trusts(instance, on).into_iter().dedup().flat_map(move |trust| openings(&self.dialed(instance, on, trust.as_ref(), &includes)))
    }

    // --- [CALLERS]

    fn has_copies(&self, program: &Address) -> bool { self.state.replicas.contains_key(program) || self.placement.run(program).is_some_and(|run| !run.trigger.is_task()) }

    pub(crate) fn consumers(&self, instance: &Instance<Hosting>) -> BTreeSet<Id<{ Kind::Machine }>> {
        self.placement.programs(instance).iter().flat_map(|program| self.targets(program)).filter_map(ComputeTarget::try_as_machine).collect()
    }

    pub(crate) fn routed_servers(&self, program: &Address) -> impl Iterator<Item = &'run Instance<Hosting>> {
        self.placement.resources.instances.iter().filter(move |instance| self.state.is_routed(instance) && self.placement.programs(instance).contains(program))
    }

    fn clients(&self, instance: &Instance<Hosting>) -> BTreeSet<Address> {
        let relays = self.placement.relays_to(instance).into_iter().map(|on| Address::from(StepKind::Machine(on.name())).child(HostDuty::OutboxRelay.into()));
        self.placement.programs(instance).into_iter().chain(relays).collect()
    }

    fn entrances(&self, workload: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        let is_routed = self.placement.is_routed(workload) || self.state.publication(workload).is_some_and(Publication::is_routed);
        let entered = self.state.entered().map(|(entrance, _)| entrance);
        self.placement.entrances.iter().cloned().chain(entered).filter(|_| is_routed).collect()
    }

    fn callers(&self, process: &Address) -> BTreeSet<ComputeTarget> {
        let entrances = self.entrances(process).into_iter().map(ComputeTarget::from);
        let gateways = self.names(process).into_iter().filter(|(_, names)| !names.listeners.is_empty()).map(|(cluster, _)| cluster.into());
        entrances.chain(gateways).chain(self.placement.dependencies.callers(process).into_iter().flat_map(|caller| self.targets(caller))).collect()
    }

    fn declared_targets(&self, program: &Address) -> BTreeSet<ComputeTarget> {
        let duty = program.on_machine().0.and_then(|machine| self.find::<Machine>(machine)).map(|machine| machine.id.clone().into());
        self.placement.on(program).0.into_keys().chain(duty).collect()
    }

    fn targets(&self, program: &Address) -> BTreeSet<ComputeTarget> {
        let copies = self.state.replicas.get(program).into_iter().flat_map(|replicas| replicas.members.values()).map(|member| member.on.clone());
        self.declared_targets(program).into_iter().chain(copies).collect()
    }

    pub(crate) fn position(&self, target: &ComputeTarget) -> NEVec<Position> {
        let namespace = match target {
            ComputeTarget::Machine(_) => Namespace::Container,
            ComputeTarget::Cluster(id) => Namespace::Pod { range: self.cluster(id).and_then(Cluster::k3s).map_or_else(Ipv4Net::default, |k3s| k3s.pods).into() },
        };
        let hosts = self.machines(target).into_iter().map(|machine| Position { host: machine.into(), namespace });
        NEVec::try_from_vec(hosts.collect()).unwrap_or_else(|| NEVec::new(Position { host: target.into(), namespace }))
    }

    fn machines<'target>(&self, target: &'target ComputeTarget) -> Vec<&'target Id<{ Kind::Machine }>>
    where 'run: 'target {
        match target {
            ComputeTarget::Machine(machine) => vec![machine],
            ComputeTarget::Cluster(id) => self.cluster(id).into_iter().flat_map(Cluster::members).collect(),
        }
    }

    fn cluster(&self, id: &Id<{ Kind::Cluster }>) -> Option<&'run Cluster> { self.find(id).or_else(|| self.state.declared.as_ref()?.clusters.find(id)) }

    // --- [GRANTS]

    pub(crate) fn located(&self) -> BTreeMap<ComputeTarget, networks::Host<String>> {
        let key = |host: &Address| self.state.hosts.get(host.on_machine().0?).cloned();
        let located = self.hosts.hosts().filter_map(|host| {
            let target = ComputeTarget::try_from(&host.id).ok()?;
            let is_known = matches!(target, ComputeTarget::Cluster(_)) || key(&host.id).is_some();
            is_known.then(|| (target, host.clone().identified(|host| key(&host).unwrap_or_else(|| format!("{}/{host}", self.own)))))
        });
        located.collect()
    }

    fn neighbors(&self, server: &Name, on: &Id<{ Kind::Machine }>) -> BTreeSet<EnvironmentAddress> {
        let key = self.state.hosts.get(on);
        self.state.leases_on(server).filter(|(_, lease)| lease.sources().any(|(_, host)| Some(&host.id) == key)).map(|(consumer, _)| consumer.clone()).collect()
    }

    fn lent_server(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, trust: Option<&paths::Trust>) -> Option<Server<String, EnvironmentAddress>> {
        let listeners = self.listeners(instance, on, trust, self.neighbors(instance.name(), on), |alias| self.project.container_name(alias));
        Some(Server { host: Some(self.state.hosts.get(on)?.clone()), listeners: listeners.collect() })
    }

    pub(crate) fn lending(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, applied: &BTreeMap<SocketAddr, BTreeSet<Source>>) -> Option<Server<String, EnvironmentAddress>> {
        let admitted = |listener: Listener<EnvironmentAddress>| match listener.binding {
            Binding::Address { address, .. } => {
                let sockets = listener.ports.iter().filter_map(|(_, port)| Some(SocketAddr::new(address.address?, port.number?.get())));
                let admits = sockets.filter_map(|socket| applied.get(&socket)).flatten().map(|source| source.range).collect();
                Listener { binding: Binding::Address { address, admits: Some(admits) }, ..listener }
            }
            Binding::Loopback | Binding::Bridge { .. } | Binding::Internet { .. } => listener,
        };
        let [_, issued] = self.trusts(instance, on);
        let Server { host, listeners } = self.lent_server(instance, on, issued.as_ref())?;
        Some(Server { host, listeners: listeners.into_iter().map(admitted).collect() })
    }

    fn lent_paths(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Vec<Path<String>> {
        let [_, issued] = self.trusts(instance, on);
        let Some((plain, current)) = self.lent_server(instance, on, None).zip(self.lent_server(instance, on, issued.as_ref())) else { return Vec::new() };
        let leases = self.state.leases_on(instance.name()).collect_vec();
        let hosts = Topology::new(self.located().into_values().chain(leases.iter().flat_map(|(_, lease)| lease.hosts.values().cloned())));
        let was_plain = |served: &ServedObject| *served.instance == *instance.name() && !served.has_certificate;
        let paths = leases.iter().flat_map(|&(project, lease)| {
            let ways = |host, server| hosts.paths(&Caller { host, namespace: Namespace::Container, project }, server).ok();
            let former = lease.logins.iter().filter(|login| issued.is_some() && matches!(login.stage, Stage::Active(_)) && login.server.as_ref().is_some_and(was_plain));
            let former = former.flat_map(|login| lease.holders(login.generation)).filter_map(|(_, host)| ways(&host.id, &plain)).flatten().collect_vec();
            lease.sources().filter_map(|(_, host)| ways(&host.id, &current)).map(first).chain(former).collect_vec()
        });
        paths.collect()
    }

    pub(crate) fn peers<P>(&self, instance: &Instance<P>, on: &Id<{ Kind::Machine }>) -> Vec<SharedNetwork> {
        let answered = self.served(on).filter(|served| self.tls_server(served, on).name() == instance.name());
        let consumers = answered.flat_map(|served| self.neighbors(served.name(), on)).collect::<BTreeSet<_>>();
        let projects = consumers.iter().map(|consumer| ownership::project(&consumer.backend, consumer.environment.name()));
        projects.map(|peer| SharedNetwork { owner: self.project.name.clone(), peer: peer.name }).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn rules(listening: impl IntoIterator<Item = (IpAddr, NonZero<u16>)>, openings: impl IntoIterator<Item = (Opening, NonZero<u16>)>) -> BTreeMap<SocketAddr, BTreeSet<Source>> {
    let closed = listening.into_iter().map(|(address, port)| (SocketAddr::new(address, port.get()), BTreeSet::new()));
    let open = openings.into_iter().map(|(Opening { source, device, address }, port)| (SocketAddr::new(address, port.get()), BTreeSet::from([Source { range: source, interface: device }])));
    grouped(closed.chain(open))
}

fn bridged(port: NonZero<u16>) -> impl Iterator<Item = (SocketAddr, BTreeSet<Source>)> {
    const BRIDGES: &str = "br-*";
    let everywhere = [IpNet::V4(Ipv4Net::default()), IpNet::V6(Ipv6Net::default())];
    everywhere.into_iter().map(move |range| (SocketAddr::new(range.addr(), port.get()), BTreeSet::from([Source { range, interface: Some(BRIDGES.to_owned()) }])))
}

fn first<T>(items: NEVec<T>) -> T { items.into_nonempty_iter().next().0 }

fn leaves<H>(path: &Path<H>) -> bool { path.route.reach() > Reach::Mesh }

fn is_plain<H>(path: &Path<H>) -> bool { path.endpoints.values().any(|endpoint| endpoint.transport == Transport::Plain) }

fn openings<H>(paths: &[Path<H>]) -> Vec<(Opening, NonZero<u16>)> { paths.iter().flat_map(Path::openings).collect() }

fn reasons(silent: BTreeMap<SocketAddr, impl Error>) -> BTreeMap<SocketAddr, String> { silent.into_iter().map(|(socket, error)| (socket, Report::new(error).to_string())).collect() }
