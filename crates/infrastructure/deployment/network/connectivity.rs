use core::error::Error;
use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::ops::Deref;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use ipnet::{IpNet, Ipv4Net};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use url::Host;
use zirbana::app::process::Lifecycle;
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
use zirbana_firewall::Policy;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{CONTAINER_AUTHORITIES, DatabaseEndpoint, Endpoint, Servers, Serving};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_postgres::connection::Pool;
use zirbana_postgres::installation::POOLER_PORT;
use zirbana_reachability::networks::{self, Interface, Reach, Topology};
use zirbana_reachability::paths::{self, Binding, Caller, Listener, Namespace, Path, Server, Transport, Unanswered, Unreachable};
use zirbana_reachability::rules::{INTERNET, Source};
use zirbana_state::exchange::Stage;

use self::hosts::Reports;
use crate::host::ownership::{self, ServiceRole, service_name};
use crate::network::ingress::Entry;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::grants::ServedObject;
use crate::state::record::{Location, Record};
use crate::state::work::routes::Publication;
use crate::state::work::steps::StepKind;
use crate::{Classified, DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod callers;
pub(crate) mod filesystems;
pub(crate) mod hosts;
mod names;
pub(crate) mod private_routes;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) enum Probe<'run> {
    Container(&'run ProjectClient),
    Host(&'run zirbana_machine::Machine),
    Pod,
}

impl Probe<'_> {
    pub(crate) async fn select<K: Ord, H>(&self, from: &Address, candidates: BTreeMap<K, NEVec<Path<H>>>) -> Result<BTreeMap<K, Path<H>>, DeploymentError> {
        let within = Duration::from(Lifecycle::START_TIMEOUT);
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

#[derive(Clone)]
pub(crate) struct Connectivity<'run> {
    operator: &'run Operator<'run>,
    own: EnvironmentAddress,
    pub placement: &'run Placement,
    pub state: &'run Snapshot,
    pub hosts: Topology<Address>,
}

impl<'run> Connectivity<'run> {
    pub(crate) fn with_state(self, state: &'run Snapshot) -> Self { Self { state, ..self } }
    const fn services(&self) -> &'run Record { &self.state.services }
    fn proxy(&self, on: &Id<{ Kind::Machine }>) -> Option<&'run Instance<Hosting>> { self.placement.servers_on(on.name()).find(|instance| instance.category == ServiceKind::ReverseProxy) }

    // --- [HOSTS]

    pub(crate) fn addresses(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let is_shared = self.hosts.hosts().nth(1).is_some() || !self.state.grants.is_empty();
        self.interfaces(machine).iter().filter(|_| is_shared).filter_map(|interface| interface.attachment.address).collect()
    }

    pub(crate) fn unencrypted_addresses(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<IpAddr> {
        let encrypted = self.interfaces(machine).iter().filter(|interface| interface.network.is_encrypted()).filter_map(|interface| interface.attachment.address).collect::<BTreeSet<_>>();
        &self.addresses(machine) - &encrypted
    }

    pub(crate) fn ranges(&self, machine: &Id<{ Kind::Machine }>) -> impl Iterator<Item = IpNet> { self.interfaces(machine).iter().flat_map(|interface| interface.network.ranges()) }

    fn interfaces(&self, machine: &Id<{ Kind::Machine }>) -> &[Interface<Address>] { self.hosts.host(&machine.into()).map_or_default(|host| host.interfaces.as_slice()) }

    // --- [CERTIFICATES]

    fn tls_server<'instance>(&self, instance: &'instance Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> &'instance Instance<Hosting>
    where 'run: 'instance {
        self.proxy(on).filter(|_| interface(instance.category).is_proxied).unwrap_or(instance)
    }

    pub(crate) fn certified(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Address {
        let server = self.tls_server(instance, on);
        server.hosting.sole_machine().map_or_else(|| server.address().child(Segment::Machine(on.name().clone())), |_| server.address())
    }

    pub(crate) fn certificate(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<&'run Certificate> { self.state.certificate(&self.certified(instance, on)) }

    pub(crate) fn server_tls(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<(&'run Certificate, BTreeSet<IpNet>)> {
        let (certificate, issued) = (self.certificate(instance, on)?, self.issued(instance, on));
        let (addresses, ports) = (self.addresses(on), self.listening_ports(instance, on));
        let leads_here = |path: &&Path<Address>| path.openings().any(|(socket, _)| addresses.contains(&socket.ip()) && ports.values().any(|port| port.get() == socket.port()));
        let given = self.state.caller_paths().map(|(.., path)| path).filter(leads_here).cloned();
        let own = self.dialed(instance, on, issued.as_ref(), |_| true).into_iter().chain(given).filter(is_plain).filter_map(|path| path.route.from);
        let lent = self.lent_paths(instance, on).into_iter().filter(is_plain).filter_map(|path| path.route.from);
        Some((certificate, own.chain(lent).flatten().collect()))
    }

    pub(crate) fn takes_certificate(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> bool {
        let is_exposed = |on: &Id<{ Kind::Machine }>| self.dialed(instance, on, None, |_| true).iter().any(leaves) || self.lent_paths(instance, on).iter().any(leaves);
        let has_tls = self.tls_server(instance, on).hosting.engine().is_some_and(ServiceEngine::serves_tls);
        has_tls && (self.certificate(instance, on).is_some() || self.services().has_certificate(instance.name()) || instance.hosting.machines().any(is_exposed))
    }

    pub(crate) fn has_loaded(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> bool {
        self.services().member(instance.name(), Some(on.name())).is_ok_and(|server| server.member.has_certificate)
    }

    fn issued(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<paths::Trust> { self.certificate(instance, on).and_then(|_| self.state.authority()) }
    fn loaded(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<paths::Trust> { self.issued(instance, on).filter(|_| self.has_loaded(instance, on)) }

    // --- [SERVERS]

    fn listening_ports(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> BTreeMap<NonZero<u16>, NonZero<u16>> { self.services().published(instance.name(), Some(on)) }

    fn server_of<H>(
        &self,
        host: H,
        (instance, on): (&Instance<Hosting>, &Id<{ Kind::Machine }>),
        trust: Option<&paths::Trust>,
        projects: BTreeSet<EnvironmentAddress>,
        named: impl Fn(&str) -> String,
    ) -> Server<H, EnvironmentAddress> {
        let (published, proxy, unencrypted) = (self.listening_ports(instance, on), self.proxy(on).map(Instance::name), self.unencrypted_addresses(on));
        let bindings = [Binding::Loopback, Binding::Bridge { projects }].into_iter().chain(self.interfaces(on).iter().map(Binding::from));
        let listeners = bindings.filter_map(|binding| {
            let is_open = matches!(&binding, Binding::Address { address, .. } if address.address.is_some_and(|address| unencrypted.contains(&address)));
            instance.listener(binding, proxy, &published, trust.filter(|_| is_open), &named)
        });
        Server { host: Some(host), listeners: listeners.collect() }
    }

    fn service(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, trust: Option<&paths::Trust>) -> Server<Address, EnvironmentAddress> {
        self.server_of(on.into(), (instance, on), trust, [self.own.clone()].into(), str::to_owned)
    }

    fn answering(&self, instance: &Instance<Hosting>) -> Result<Server<Address, EnvironmentAddress>, DeploymentError> {
        let on = self.state.writer_of(instance).ok_or_else(|| PlanError::unissued(instance.address(), IssuedValue::Endpoint))?;
        Ok(self.service(instance, on, self.loaded(instance, on).as_ref()))
    }

    fn listening(&self, machine: &Id<{ Kind::Machine }>, port: Option<NonZero<u16>>, bound: Option<&BTreeSet<IpAddr>>) -> Server<Address, EnvironmentAddress> {
        let ports = BTreeMap::from([("copy".to_owned(), paths::Endpoint { port, .. })]);
        let interfaces = self.interfaces(machine).iter().filter(|interface| bound.zip(interface.attachment.address).is_none_or(|(bound, address)| bound.contains(&address)));
        Server::listening(Some(machine.into()), interfaces.map(Binding::from), &ports)
    }

    // --- [CONNECTIONS]

    pub(crate) async fn connect(
        &self,
        on: &ComputeTarget,
        probe: &Probe<'_>,
        servers: impl IntoIterator<Item = &'run Instance<Hosting>>,
        authorities: Option<String>,
    ) -> Result<(Servers<'run>, BTreeMap<Address, Path<Address>>), DeploymentError> {
        let from = match probe {
            Probe::Host(_) => NEVec::new(self.caller(on.into(), Namespace::Host)),
            Probe::Container(_) | Probe::Pod => self.callers_on(on),
        };
        let is_away = |instance: &Instance<Hosting>| self.state.writer_of(instance).is_some_and(|on| !self.state.target(on.name()).retains_work());
        let candidates = servers.into_iter().map(|instance| Ok((instance, self.paths(&from, instance)?))).collect::<Result<Vec<_>, DeploymentError>>()?;
        let (away, present): (BTreeMap<_, _>, BTreeMap<_, _>) = candidates.into_iter().partition_map(|(instance, paths)| {
            let name = instance.name().clone();
            if is_away(instance) { Either::Left((name, first(paths))) } else { Either::Right((name, paths)) }
        });
        let (caller, selected) = (from.first(), probe.select(&from.first().host, present).await?.into_iter().chain(away).collect::<BTreeMap<_, _>>());
        let endpoint = |instance: &Instance<Hosting>| match selected.get(instance.name()) {
            Some(path) => Endpoint::new(instance.category, &path.endpoints),
            None if self.state.admits(self.environment, &instance.address().child(Segment::Runtime), &caller.host) => self.state.database_endpoint(instance).map(Endpoint::Database),
            None => None,
        };
        let servers = self.serving(caller, endpoint, authorities);
        let paths = selected.into_iter().filter(|(_, path)| path.route.reach() != Reach::Machine).map(|(server, path)| (self.state.services.address(&server), path));
        Ok((servers, paths.collect()))
    }

    pub(crate) fn planned(&self, caller: Caller<Address, EnvironmentAddress>, authorities: Option<String>) -> Servers<'run> {
        let from = NEVec::new(caller);
        let beside = |instance: &Instance<Hosting>| {
            let path = first(self.paths(&from, instance).ok()?);
            Endpoint::new(instance.category, &path.endpoints).filter(|_| path.route.reach() == Reach::Machine && instance.hosting.engine() != Some(ServiceEngine::Postgres))
        };
        self.serving(from.first(), beside, authorities)
    }

    fn serving(&self, caller: &Caller<Address, EnvironmentAddress>, endpoint: impl Fn(&Instance<Hosting>) -> Option<Endpoint>, authorities: Option<String>) -> Servers<'run> {
        let services = self.placement.resources.instances.iter().map(|instance| {
            let name = instance.name();
            (name.clone(), Serving { endpoint: self.routed(caller, instance).or_else(|| endpoint(instance)), credentials: self.services().credentials(name) })
        });
        let authorities = authorities.map_or(Cow::Borrowed(CONTAINER_AUTHORITIES), Cow::Owned);
        let bundle = self.state.trust.as_ref().map(Trust::bundle);
        Servers { services: services.collect(), workloads: self.workloads(caller), bundle, authorities }
    }

    fn routed(&self, caller: &Caller<Address, EnvironmentAddress>, instance: &Instance<Hosting>) -> Option<Endpoint> {
        let on = Id::<{ Kind::Machine }>::try_from(&caller.host).ok()?;
        let pooler = self.services().instances.get(instance.name())?.poolers.get(&Location::from(Some(&on))).filter(|pooler| pooler.is_ready())?;
        let (host, port) = match caller.namespace {
            Namespace::Host => (Host::Ipv4(Ipv4Addr::LOCALHOST), pooler.port),
            Namespace::Container => (Host::Domain(ServiceRole::Pooler.alias(instance.name())), POOLER_PORT),
            Namespace::Pod { .. } => return None,
        };
        Some(Endpoint::Database(DatabaseEndpoint { host, port, tls: Transport::Plain, pool: Some(Pool::Routed) }))
    }

    fn workloads(&self, Caller { host, namespace, .. }: &Caller<Address, EnvironmentAddress>) -> BTreeMap<Address, paths::Endpoint> {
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
            let (host, port) = match namespace {
                Namespace::Host => (Host::Ipv4(Ipv4Addr::LOCALHOST), published),
                Namespace::Container | Namespace::Pod { .. } => (Host::Domain(hostname), port),
            };
            (workload, paths::Endpoint { host: Some(host), port, .. })
        });
        workloads.collect()
    }

    // --- [PATHS]

    pub(crate) fn paths(&self, from: &NEVec<Caller<Address, EnvironmentAddress>>, instance: &Instance<Hosting>) -> Result<NEVec<Path<Address>>, DeploymentError> {
        Ok(self.hosts.common_paths(from, &self.answering(instance)?)?.into_nonempty_iter().map(first).collect())
    }

    pub(crate) fn member_endpoints(&self, instance: &Instance<Hosting>, from: &Caller<Address, EnvironmentAddress>, to: &Id<{ Kind::Machine }>) -> Result<Vec<DatabaseEndpoint>, DeploymentError> {
        let loaded = self.loaded(instance, to);
        let paths = self.hosts.paths(from, &self.service(instance, to, loaded.as_ref()))?;
        let reached = paths.iter().filter_map(|path| Endpoint::new(instance.category, &path.endpoints)?.try_as_database());
        let encrypted = |endpoint: &DatabaseEndpoint| Some(DatabaseEndpoint { tls: Transport::Tls(loaded.clone()?), ..endpoint.clone() });
        Ok(reached.flat_map(|endpoint| [Some(endpoint.clone()), encrypted(&endpoint)].into_iter().flatten()).collect())
    }

    pub(crate) fn backend_addresses(&self, place: &ComputeTarget, machine: &Id<{ Kind::Machine }>) -> Result<Option<Vec<IpAddr>>, DeploymentError> {
        let server = self.listening(machine, None, None);
        let paths = (place.try_as_machine_ref() != Some(machine)).then(|| self.hosts.common_paths(&self.callers_on(place), &server)).transpose()?;
        Ok(paths.map(|paths| paths.iter().flatten().filter_map(|path| path.route.opening()).map(|(address, _)| address).collect()))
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

    fn first_paths(&self, from: &ComputeTarget, server: &Server<Address, EnvironmentAddress>) -> Vec<Path<Address>> {
        self.hosts.common_paths(&self.callers_on(from), server).ok().map(first).into_iter().flatten().collect()
    }

    fn dialed(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, trust: Option<&paths::Trust>, includes: impl Fn(&Address) -> bool) -> Vec<Path<Address>> {
        let server = self.service(instance, on, trust);
        let programs = self.clients(instance).into_iter().filter(|program| includes(program)).flat_map(|program| self.targets(&program));
        let standbys = instance.hosting.machines().filter(|member| *member != on && includes(&instance.address())).cloned().map(ComputeTarget::from);
        programs.chain(standbys).unique().flat_map(|from| self.first_paths(&from, &server)).collect()
    }

    // --- [OPENINGS]

    pub(crate) fn published(&self, machine: &Id<{ Kind::Machine }>) -> Policy {
        let servers = self.placement.servers_on(machine.name()).map(|instance| {
            let called = self.opened(instance, machine, |caller| !self.has_copies(caller));
            (self.listening_ports(instance, machine).into_values().collect(), called.chain(openings(&self.lent_paths(instance, machine))).collect())
        });
        &self.guarded(machine, servers.chain(self.file_openings(machine)), |caller| !self.has_copies(caller)) | &self.entrance(machine)
    }

    pub(crate) fn published_by(&self, process: &Address) -> BTreeMap<&Id<{ Kind::Machine }>, Policy> {
        let (targets, callers) = (self.targets(process), self.callers(process));
        let called = self.placement.dependencies.called_by(process).into_iter().map(|called| (called, &targets));
        let copies = iter::once((process, &callers)).chain(called).flat_map(|(workload, from)| {
            let members = self.state.replicas_of(workload).members.values().flat_map(|member| self.machines(&member.on).into_iter().map(move |machine| (machine, member)));
            members.map(move |(machine, member)| {
                let is_node = member.on.try_as_cluster_ref().is_some() && from.contains(&ComputeTarget::from(machine.clone()));
                let opened = member.ports.values().flat_map(|&port| {
                    let copy = self.listening(machine, Some(port), member.addresses.as_ref());
                    from.iter().flat_map(|from| openings(&self.first_paths(from, &copy))).chain(bridged(port).filter(|_| is_node)).collect_vec()
                });
                (machine, Some((member.ports.values().copied().filter(|_| workload == process).collect_vec(), opened.collect::<BTreeSet<_>>())))
            })
        });
        let servers = self.placement.resources.instances.iter().filter(|instance| self.clients(instance).contains(process)).flat_map(|instance| {
            let opened = |machine| (machine, Some((Vec::new(), self.opened(instance, machine, |caller| caller == process).collect())));
            instance.hosting.machines().map(opened).collect_vec()
        });
        let operation = process.operation();
        let ruled = self.state.ruled_machines(&operation).map(|machine| (machine, None));
        let servers = grouped::<_, _, Vec<_>>(copies.chain(servers).chain(ruled)).into_iter();
        servers.map(|(machine, servers)| (machine, self.guarded(machine, servers, |caller| caller == process))).collect()
    }

    fn guarded(&self, machine: &Id<{ Kind::Machine }>, servers: impl IntoIterator<Item = (Vec<NonZero<u16>>, BTreeSet<(SocketAddr, Source)>)>, is_caller: impl Fn(&Address) -> bool) -> Policy {
        let given = self.state.running_paths().filter(|(caller, ..)| is_caller(caller)).flat_map(|(.., path)| path.openings());
        let addresses = self.addresses(machine);
        let (ports, openings): (Vec<_>, Vec<_>) = servers.into_iter().unzip();
        let listening = ports.into_iter().flatten().cartesian_product(&addresses).map(|(port, address)| SocketAddr::new(*address, port.get()));
        Policy::publishing(listening, openings.into_iter().flatten().chain(given).filter(|(socket, _)| socket.ip().is_unspecified() || addresses.contains(&socket.ip())))
    }

    fn entrance(&self, machine: &Id<{ Kind::Machine }>) -> Policy {
        let has_visitors = self.placement.entrances.contains(machine) && self.view.routes().any(|addressed| addressed.route.visibility() == Visibility::Private);
        let ports = [Entry::Private, Entry::PrivateTls].into_iter().filter(|_| has_visitors).filter_map(|entry| NonZero::new(entry.port()));
        let listeners = ports.cartesian_product(self.interfaces(machine)).collect_vec();
        let listening = listeners.iter().filter_map(|(port, interface)| Some(SocketAddr::new(interface.attachment.address?, port.get())));
        Policy::publishing(listening, listeners.iter().flat_map(|(port, interface)| interface.visitors(*port)))
    }

    fn opened(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, includes: impl Fn(&Address) -> bool) -> impl Iterator<Item = (SocketAddr, Source)> {
        [self.loaded(instance, on), self.issued(instance, on)].into_iter().dedup().flat_map(move |trust| openings(&self.dialed(instance, on, trust.as_ref(), &includes)))
    }

    // --- [CALLERS]

    pub(crate) fn poolers(&self, instance: &Instance<Hosting>) -> BTreeSet<Id<{ Kind::Machine }>> {
        if instance.hosting.engine() != Some(ServiceEngine::Postgres) {
            return BTreeSet::new();
        }
        let targets = self.placement.dependencies.consumers(&instance.address()).into_iter().flat_map(|program| self.targets(program)).collect::<BTreeSet<_>>();
        let is_granted = instance.shares.iter().any(|share| self.environment.grants.iter().any(|grant| grant.from == share.owner));
        let has_outsiders = is_granted || targets.iter().any(|target| target.try_as_cluster_ref().is_some()) || self.state.leases_on(instance.name()).next().is_some();
        let beside = instance.hosting.machines().filter(|_| has_outsiders).cloned();
        targets.into_iter().filter_map(ComputeTarget::try_as_machine).chain(beside).collect()
    }

    pub(crate) fn pooled_servers(&self, program: &Address) -> impl Iterator<Item = &'run Instance<Hosting>> {
        let servers = self.placement.resources.instances.iter().filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres));
        servers.filter(move |instance| self.placement.dependencies.consumers(&instance.address()).contains(program))
    }

    pub(crate) fn caller(&self, host: Address, namespace: Namespace) -> Caller<Address, EnvironmentAddress> { Caller { host, namespace, project: self.own.clone() } }

    fn callers_on(&self, target: &ComputeTarget) -> NEVec<Caller<Address, EnvironmentAddress>> {
        let namespace = match target {
            ComputeTarget::Machine(_) => Namespace::Container,
            ComputeTarget::Cluster(id) => Namespace::Pod { range: self.cluster(id).and_then(Cluster::k3s).map_or_else(Ipv4Net::default, |k3s| k3s.pods).into() },
        };
        let hosts = self.machines(target).into_iter().map(|machine| self.caller(machine.into(), namespace));
        NEVec::try_from_vec(hosts.collect()).unwrap_or_else(|| NEVec::new(self.caller(target.into(), namespace)))
    }

    fn has_copies(&self, program: &Address) -> bool { self.state.replicas.contains_key(program) || self.placement.run(program).is_some_and(|run| !run.trigger.is_task()) }

    fn clients(&self, instance: &Instance<Hosting>) -> BTreeSet<Address> {
        let relays = self.placement.relays_to(instance).into_iter().map(|on| Address::from(StepKind::Machine(on.name())).child(HostDuty::OutboxRelay.into()));
        self.placement.dependencies.consumers(&instance.address()).into_iter().cloned().chain(relays).collect()
    }

    fn entrances(&self, workload: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        let is_routed = self.placement.is_routed(workload) || self.state.publication(workload).is_some_and(Publication::is_routed);
        let entered = self.state.entered().map(|(entrance, _)| entrance);
        self.placement.entrances.iter().cloned().chain(entered).filter(|_| is_routed).collect()
    }

    fn callers(&self, process: &Address) -> BTreeSet<ComputeTarget> {
        let entrances = self.entrances(process).into_iter().map(ComputeTarget::from);
        let gateways = self.names(process).into_iter().filter(|(_, names)| !names.listeners.is_empty()).map(|(cluster, _)| cluster.into());
        entrances.chain(gateways).chain(self.placement.dependencies.consumers(process).into_iter().flat_map(|caller| self.targets(caller))).collect()
    }

    fn declared_targets(&self, program: &Address) -> BTreeSet<ComputeTarget> {
        let duty = program.on_machine().0.and_then(|machine| self.find::<Machine>(machine)).map(|machine| machine.id.clone().into());
        self.placement.on(program).0.into_keys().chain(duty).collect()
    }

    fn targets(&self, program: &Address) -> BTreeSet<ComputeTarget> {
        let copies = self.state.replicas_of(program).members.values().map(|member| member.on.clone());
        self.declared_targets(program).into_iter().chain(copies).collect()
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

    pub(crate) fn lending(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Option<Server<String, EnvironmentAddress>> {
        let open = &self.state.host_rules(on.name()).published;
        let admitted = |listener: Listener<EnvironmentAddress>| match listener.binding {
            Binding::Address { address, .. } => {
                let sockets = listener.endpoints.values().filter_map(paths::Endpoint::address);
                let admits = sockets.filter_map(|socket| open.get(&socket)).flatten().map(|source| source.range).collect();
                Listener { binding: Binding::Address { address, admits: Some(admits) }, ..listener }
            }
            Binding::Loopback | Binding::Bridge { .. } | Binding::Internet { .. } => listener,
        };
        let Server { host, listeners } = self.lent_server(instance, on, self.issued(instance, on).as_ref())?;
        Some(Server { host, listeners: listeners.into_iter().map(admitted).collect() })
    }

    pub(crate) fn peers<P>(&self, instance: &Instance<P>, on: &Id<{ Kind::Machine }>) -> Vec<SharedNetwork> {
        let answered = self.placement.servers_on(on.name()).filter(|served| self.tls_server(served, on).name() == instance.name());
        let consumers = answered.flat_map(|served| self.neighbors(served.name(), on)).collect::<BTreeSet<_>>();
        let projects = consumers.iter().map(|consumer| ownership::project(&consumer.backend, consumer.environment.name()));
        projects.map(|peer| SharedNetwork { owner: self.project.name.clone(), peer: peer.name }).collect()
    }

    fn neighbors(&self, server: &Name, on: &Id<{ Kind::Machine }>) -> BTreeSet<EnvironmentAddress> {
        let key = self.state.hosts.get(on);
        self.state.leases_on(server).filter(|(_, lease)| lease.sources().any(|(_, host)| Some(&host.id) == key)).map(|(consumer, _)| consumer.clone()).collect()
    }

    fn lent_server(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>, trust: Option<&paths::Trust>) -> Option<Server<String, EnvironmentAddress>> {
        Some(self.server_of(self.state.hosts.get(on)?.clone(), (instance, on), trust, self.neighbors(instance.name(), on), |alias| self.project.container_name(alias)))
    }

    fn lent_paths(&self, instance: &Instance<Hosting>, on: &Id<{ Kind::Machine }>) -> Vec<Path<String>> {
        let issued = self.issued(instance, on);
        let Some((plain, current)) = self.lent_server(instance, on, None).zip(self.lent_server(instance, on, issued.as_ref())) else { return Vec::new() };
        let leases = self.state.leases_on(instance.name()).collect_vec();
        let hosts = Topology::new(self.located().into_values().chain(leases.iter().flat_map(|(_, lease)| lease.hosts.values().cloned())));
        let was_plain = |served: &ServedObject| *served.instance == *instance.name() && !served.has_certificate;
        let paths = leases.iter().flat_map(|&(project, lease)| {
            let ways = |host: &String, server| hosts.paths(&Caller { host: host.clone(), namespace: Namespace::Container, project: project.clone() }, server).ok();
            let former = lease.logins.iter().filter(|login| issued.is_some() && matches!(login.stage, Stage::Active(_)) && login.server.as_ref().is_some_and(was_plain));
            let former = former.flat_map(|login| lease.holders(login.generation)).filter_map(|(_, host)| ways(&host.id, &plain)).flatten().collect_vec();
            lease.sources().filter_map(|(_, host)| ways(&host.id, &current)).map(first).chain(former).collect_vec()
        });
        paths.collect()
    }
}

impl<'run> Deref for Connectivity<'run> {
    type Target = Operator<'run>;

    fn deref(&self) -> &Operator<'run> { self.operator }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn connectivity<'run>(&'run self, placement: &'run Placement, state: &'run Snapshot, reports: Reports<'run>) -> Connectivity<'run> {
        Connectivity { operator: self, own: self.own_address(), placement, state, hosts: self.reported_hosts(reports, Some(state)) }
    }
}

impl Classified for Unanswered {
    fn class(&self) -> FailureClass { FailureClass::Unavailable }
}

impl Classified for Unreachable {
    fn class(&self) -> FailureClass { FailureClass::Unavailable }
}

fn bridged(port: NonZero<u16>) -> impl Iterator<Item = (SocketAddr, Source)> {
    const BRIDGES: &str = "br-*";
    INTERNET.into_iter().map(move |range| (SocketAddr::new(range.addr(), port.get()), Source { range, interface: Some(BRIDGES.to_owned()) }))
}

fn first<T>(items: NEVec<T>) -> T { items.into_nonempty_iter().next().0 }
fn leaves<H>(path: &Path<H>) -> bool { path.route.reach() > Reach::Mesh }
fn is_plain<H>(path: &Path<H>) -> bool { path.endpoints.values().any(|endpoint| endpoint.transport == Transport::Plain) }
fn openings<H>(paths: &[Path<H>]) -> Vec<(SocketAddr, Source)> { paths.iter().flat_map(Path::openings).collect() }
fn reasons(silent: BTreeMap<SocketAddr, impl Error>) -> BTreeMap<SocketAddr, String> { silent.into_iter().map(|(socket, error)| (socket, Report::new(error).to_string())).collect() }
