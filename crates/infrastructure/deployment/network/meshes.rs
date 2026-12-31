use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use ipnet::{IpNet, Ipv4Net};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NonEmptyIterator, nebts};
use uuid::Uuid;
use zirbana::cluster::Cluster;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::ports::LASTING;
use zirbana_firewall::{HostPolicy, Manager};
use zirbana_mesh_networks::access::{Caller, Connection, ExternalPolicy, Rules};
use zirbana_mesh_networks::wireguard::{self, Evidence, Member, Network, PublicKey, Settings};
use zirbana_mesh_networks::{Detachment, Membership, Mesh, MeshError};
use zirbana_provisioning::desired::ObservedState;
use zirbana_reachability::networks::{Host, NetworkIdentity};
use zirbana_reachability::rules::{IngressRule, Ports, Protocol};
use zirbana_ssh::Client;
use zirbana_ssh::keys::HashAlg;

use crate::host::each;
use crate::host::ownership;
use crate::operator::{Claimed, Context, Operator};
use crate::plan::notes::Note;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::work::meshes::{JoinedMesh, MembershipRequest, MeshConfiguration, MeshHost, RecordedMesh, WireguardNetwork};
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATIONS]

#[derive(Debug, Clone)]
pub(crate) struct DeclaredMesh {
    pub id: Uuid,
    pub mesh: network::Mesh,
    pub configuration: MeshConfiguration,
    pub members: BTreeSet<Id<{ Kind::Machine }>>,
    pub joining: BTreeSet<Id<{ Kind::Machine }>>,
}

impl Operator<'_> {
    pub(crate) fn declared_mesh(
        &self,
        state: &Snapshot,
        reported: impl IntoIterator<Item = IpNet>,
        is_changed: impl Fn(&Id<{ Kind::Machine }>) -> bool,
    ) -> Result<Option<DeclaredMesh>, DeploymentError> {
        let Some(mesh) = self.mesh() else { return Ok(None) };
        let name = mesh.to_string();
        let recorded = state.membership_requests().find_map(|(_, id, request)| (request.mesh.to_string() == name).then_some(id));
        let id = recorded.unwrap_or_else(|| Uuid::new_v5(&ownership::owner(&self.project), name.as_bytes()));
        let belongs = |machine: &Machine| match state.target(machine).availability {
            Availability::Absent => false,
            Availability::Off { .. } | Availability::Lost { .. } => state.enrollments(machine.id.name()).any(|enrollment| enrollment.mesh == id),
            Availability::Ordered { .. } | Availability::Active | Availability::Cordoned { .. } => true,
        };
        let members = self.environment.hosts().filter(|machine| belongs(machine)).map(|machine| machine.id.clone()).collect::<BTreeSet<_>>();
        let configuration = match mesh {
            network::Mesh::Netbird(_) | network::Mesh::Tailscale(_) => MeshConfiguration::Account(mesh.clone()),
            network::Mesh::Wireguard(declared) =>
                MeshConfiguration::Wireguard(self.wireguard_network(state.mesh(id), declared, &members, reported).map_err(|reason| DeploymentError::refused(self.name(), reason))?),
        };
        let joining = members.iter().filter(|machine| is_changed(machine) && !state.target(machine.name()).is_down()).cloned().collect();
        Ok(Some(DeclaredMesh { id, mesh: mesh.clone(), configuration, members, joining }))
    }

    fn wireguard_network(
        &self,
        mesh: RecordedMesh<'_>,
        declared: &network::Wireguard,
        machines: &BTreeSet<Id<{ Kind::Machine }>>,
        reported: impl IntoIterator<Item = IpNet>,
    ) -> Result<WireguardNetwork, String> {
        let networks = self.environment.networks.iter().flat_map(|network| network.prefixes().chain(network.subnets.iter().flat_map(|subnet| &subnet.routes).map(|route| route.to)));
        let clusters = self.environment.clusters.iter().filter_map(Cluster::k3s).flat_map(|k3s| [k3s.pods, k3s.services]).map(IpNet::from);
        let occupied = networks.chain(clusters).filter(|range| range.prefix_len() > 0).collect::<BTreeSet<_>>();
        let requested = mesh.requests().filter_map(|(_, request)| if let network::Mesh::Wireguard(network::Wireguard { range, .. }) = request.mesh { range } else { None });
        let current = mesh.wireguard().map(|peers| peers.declared.range).into_iter().chain(requested).collect_vec();
        let is_free = |range: &Ipv4Net| occupied.iter().all(|other| !network::overlap(other, &IpNet::V4(*range)));
        let range = declared.range.or_else(|| current.iter().copied().find(is_free));
        let range = range.or_else(|| wireguard::free_range(mesh.id, &occupied.iter().copied().chain(reported).collect())).or_else(|| current.first().copied());
        let range = range.ok_or("its machines and networks use every private range. State one as `range` of its mesh")?;
        let settings = Settings { id: mesh.id, ranges: NEBTreeSet::new(range), port: declared.port, mtu: declared.mtu };
        let addresses = settings.assign(machines.iter().map(|machine| machine.name().as_ref()), &mesh.assigned_addresses()).map_err(|full| full.to_string())?;
        let assigned = |machine: &Id<{ Kind::Machine }>| addresses.get(machine.name().as_ref())?.iter().copied().find(|address| range.contains(address));
        let members = machines.iter().filter_map(|machine| Some((machine.clone(), assigned(machine)?))).collect();
        Ok(WireguardNetwork { range, port: declared.port, mtu: declared.mtu, relay: declared.relay.clone(), members })
    }
}

impl DeclaredMesh {
    pub(crate) fn request(&self, machine: &Id<{ Kind::Machine }>) -> Option<MembershipRequest> {
        match &self.configuration {
            MeshConfiguration::Account(mesh) => self.members.contains(machine).then(|| MembershipRequest { mesh: mesh.clone(), .. }),
            MeshConfiguration::Wireguard(WireguardNetwork { range, members, .. }) => {
                let mesh = network::Wireguard { range: Some(*range), .. }.into();
                members.get(machine).map(|&address| MembershipRequest { mesh, address: Some(address) })
            }
        }
    }

    pub(crate) fn is_served(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool {
        let joined = self.request(machine).zip(state.mesh(self.id).member(machine.name()));
        joined.is_some_and(|(request, joined)| !request.addresses(&joined.membership).is_empty())
    }

    pub(crate) const fn range(&self) -> IpNet {
        const SHARED: IpNet = IpNet::V4(Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10));
        match &self.configuration {
            MeshConfiguration::Account(_) => SHARED,
            MeshConfiguration::Wireguard(network) => IpNet::V4(network.range),
        }
    }

    async fn observe_rules(&self, network: Mesh, connections: Option<BTreeSet<Connection>>) -> Result<ObservedNetwork, DeploymentError> {
        let rules = OptionFuture::from(connections.as_ref().map(|connections| network.compare(self.id, connections))).await.transpose()?.unwrap_or_default();
        let differences = (!rules.is_current()).then_some("rules").into_iter().collect();
        let wider = (!rules.wider.is_empty()).then(|| Note::WiderRules { mesh: self.mesh.to_string(), rules: rules.wider.clone() });
        let notes = self.prerequisites(&network).await?.into_iter().chain(external(&self.mesh, rules)).chain(wider).collect();
        Ok(ObservedNetwork { network, differences, notes })
    }

    async fn prerequisites(&self, network: &Mesh) -> Result<Option<Note>, DeploymentError> {
        let needs = network.prerequisites().await?.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        Ok((!needs.is_empty()).then(|| Note::MeshPrerequisites { mesh: self.mesh.to_string(), needs }))
    }
}

struct ObservedNetwork {
    network: Mesh,
    differences: Vec<&'static str>,
    notes: Vec<Note>,
}

// --- [PEERS]

#[derive(Debug, Clone)]
pub(crate) struct Peers<'state> {
    pub mesh: RecordedMesh<'state>,
    pub declared: WireguardNetwork,
    pub ranges: NEBTreeSet<Ipv4Net>,
    pub hosts: BTreeMap<Id<{ Kind::Machine }>, MeshHost>,
    pub machines: BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine>,
}

impl Peers<'_> {
    pub(crate) fn among(self, is_member: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Self {
        let members = self.declared.members.into_iter().filter(|(machine, _)| is_member(machine)).collect();
        Self { declared: WireguardNetwork { members, ..self.declared }, ..self }
    }

    fn address(&self, member: &str) -> Option<Address> { self.declared.members.keys().find(|machine| machine.name().as_ref() == member).map(Address::from) }

    fn members(&self, keys: &BTreeMap<&str, PublicKey>) -> impl Iterator<Item = Member> {
        let Self { declared: WireguardNetwork { relay, members, .. }, hosts, machines, .. } = self;
        members.keys().map(move |machine| {
            let (name, known) = (machine.name().to_string(), hosts.get(machine));
            let named = |host: Address| host.root().try_as_machine_ref().map_or_else(|| host.to_string(), Name::to_string);
            Member {
                key: keys.get(name.as_str()).copied(),
                machine: machines.get(machine).cloned(),
                relays: relay.as_ref() == Some(machine),
                public: known.map_or_default(|known| known.public.clone()),
                host: known.map_or(Host { id: name, .. }, |known| known.host.clone().identified(named)),
            }
        })
    }

    pub(crate) fn policies(&self) -> BTreeMap<String, HostPolicy> {
        let admitted = wireguard::admissions(self.members(&BTreeMap::new()), self.declared.port);
        admitted.into_iter().map(|(name, admissions)| (name, HostPolicy { admissions, ..HostPolicy::default() })).collect()
    }

    pub(crate) fn network(&self) -> Result<Network, DeploymentError> {
        let Self { mesh, declared: WireguardNetwork { port, mtu, .. }, ranges, .. } = self;
        let settings = Settings { id: mesh.id, ranges: ranges.clone(), port: *port, mtu: *mtu };
        Network::new(settings, self.members(&mesh.keys()?), &mesh.assigned_addresses()).map_err(|full| DeploymentError::reported(FailureClass::Refused, full))
    }
}

impl<'state> RecordedMesh<'state> {
    pub(crate) fn peers(self, declared: WireguardNetwork, hosts: BTreeMap<Id<{ Kind::Machine }>, MeshHost>) -> Peers<'state> {
        let held = self.present().chain(self.behind(declared.range.into()));
        let former = held.flat_map(|(_, joined)| &joined.membership.ranges).filter_map(|range| if let IpNet::V4(range) = range { Some(*range) } else { None });
        let ranges = nonempty_collections::iter::once(declared.range).chain(former).collect();
        Peers { mesh: self, declared, ranges, hosts, machines: BTreeMap::new() }
    }

    pub(crate) fn wireguard(self) -> Option<Peers<'state>> {
        match self.connected()? {
            (MeshConfiguration::Wireguard(network), hosts) => Some(self.peers(network.clone(), hosts.clone())),
            (MeshConfiguration::Account(_), _) => None,
        }
    }

    fn keys(self) -> Result<BTreeMap<&'state str, PublicKey>, DeploymentError> {
        self.members().map(|(machine, joined)| Ok((machine.as_ref(), PublicKey::try_from(&joined.membership).map_err(|error| DeploymentError::reported(FailureClass::Defect, error))?))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

impl Operator<'_> {
    pub(crate) async fn observe_mesh(
        &self,
        declared: &DeclaredMesh,
        hosts: &BTreeMap<Id<{ Kind::Machine }>, MeshHost>,
        reached: &BTreeMap<Id<{ Kind::Machine }>, Client>,
        state: &Snapshot,
    ) -> Result<(Vec<(Address, ObservedState)>, Vec<Note>), DeploymentError> {
        let mesh = state.mesh(declared.id);
        let ObservedNetwork { network, differences, notes } = match &declared.configuration {
            MeshConfiguration::Account(account) => declared.observe_rules(self.accounts.mesh(account).await?, mesh.connected().map(|_| self.connections(mesh, |_| true))).await?,
            MeshConfiguration::Wireguard(network) => {
                let machines = reached.iter().map(|(machine, client)| (machine.clone(), client.clone().into())).collect();
                self.observe_peers(declared, Peers { machines, ..mesh.peers(network.clone(), hosts.clone()) }).await?
            }
        };
        let members = reached.iter().filter_map(|(machine, client)| Some((machine.name(), client, declared.request(machine)?)));
        let members = each(members, self.run.parallel, async |(machine, client, request)| mesh.presence(&network, &request, machine, client).await).await;
        let is_settled = members.iter().all(|(_, observed)| *observed == ObservedState::Current);
        let differences = differences.into_iter().chain((!is_settled).then_some("members")).map(str::to_owned).collect::<BTreeSet<_>>();
        let connected = if mesh.connected().is_some() { differences.into() } else { ObservedState::Absent };
        let clusters = self.environment.clusters.iter().filter_map(|cluster| Some((&cluster.id, cluster.k3s()?)));
        let taken = clusters.flat_map(|(cluster, k3s)| [k3s.pods, k3s.services].map(|range| (cluster, range))).filter(|(_, range)| network::overlap(&declared.range(), &IpNet::V4(*range)));
        let overlapping = taken.map(|(cluster, range)| Note::OverlappingRange { mesh: declared.mesh.to_string(), cluster: cluster.into(), range });
        Ok((members.into_iter().chain([(Segment::Mesh(declared.id).into(), connected)]).collect(), notes.into_iter().chain(overlapping).collect()))
    }

    async fn observe_peers(&self, declared: &DeclaredMesh, peers: Peers<'_>) -> Result<ObservedNetwork, DeploymentError> {
        let recorded = peers.mesh.wireguard().map_or_default(|peers| peers.hosts);
        let is_moved = peers.hosts.iter().any(|(machine, host)| recorded.get(machine) != Some(host));
        let peers = Peers { hosts: recorded.into_iter().chain(peers.hosts).collect(), ..peers };
        let network = peers.network()?;
        let Evidence { outdated, unreached } = network.evidence(Duration::ZERO).await;
        let differences = [("hosts", is_moved), ("peers", !outdated.is_empty()), ("connections", !unreached.is_empty())].into_iter().filter(|(_, differs)| *differs).map(|(field, _)| field);

        let located = peers.clone().among(|machine| peers.hosts.contains_key(machine));
        let addressed = located.network()?;
        let pairs = addressed.relayed().filter_map(|(_, pair)| pair.try_map(|member| located.address(member))).collect_vec();
        let relayed = peers.declared.relay.as_ref().filter(|_| !pairs.is_empty()).map(|relay| Note::RelayedTraffic { relay: relay.into(), pairs });
        let closed = self.closed_ports(&located, &addressed, &unreached).await;
        let notes = declared.prerequisites(&addressed.into()).await?.into_iter().chain(relayed).chain(closed).collect();
        Ok(ObservedNetwork { network: network.into(), differences: differences.collect(), notes })
    }

    pub(crate) async fn closed_ports(&self, peers: &Peers<'_>, network: &Network, unreached: &BTreeMap<&str, BTreeSet<&str>>) -> Vec<Note> {
        let joined = peers.mesh.members().map(|(machine, _)| machine.as_ref()).collect::<BTreeSet<&str>>();
        let dialed = peers.declared.members.keys().filter_map(|machine| {
            let name: &str = machine.name().as_ref();
            let silent = unreached.get(name);
            let expected = network.callers(name).into_iter().filter(|caller| !(joined.contains(name) && joined.contains(caller)));
            let callers = silent.into_iter().flatten().copied().chain(expected).filter_map(|caller| peers.address(caller)).collect::<BTreeSet<_>>();
            (!callers.is_empty()).then_some((machine, callers, silent.is_some()))
        });
        let closed = each(dialed.collect_vec(), self.run.parallel, async |(machine, callers, is_silent)| {
            let manager = OptionFuture::from(peers.machines.get(machine).map(Manager::active)).await.and_then(|read| read.ok().flatten());
            let is_closed = is_silent || manager.is_some();
            is_closed.then(|| Note::ClosedPort { machine: machine.into(), port: peers.declared.port, callers, manager: manager.map(|manager| manager.to_string()) })
        });
        closed.await.into_iter().flatten().collect()
    }
}

// --- [RECORDS]

impl MeshHost {
    pub(crate) fn new(host: &Host<Address>, public: BTreeSet<IpAddr>) -> Self {
        let interfaces = host.interfaces.iter().filter(|interface| !matches!(interface.network.identity, Some(NetworkIdentity::Mesh(_)))).cloned().collect::<Vec<_>>();
        let addresses = interfaces.iter().filter_map(|interface| interface.attachment.address).collect();
        Self { host: Host { id: host.id.clone(), addresses, egress: host.egress.clone(), interfaces }, public }
    }
}

impl Snapshot {
    pub(crate) fn mesh_policies(&self, machine: &Name) -> impl Iterator<Item = HostPolicy> {
        self.connected_meshes().filter_map(move |(id, _)| self.mesh(id).wireguard()?.policies().remove::<str>(machine.as_ref()))
    }

    pub(crate) fn connected_meshes(&self) -> impl Iterator<Item = (Uuid, &MeshConfiguration)> {
        self.records.keys().filter_map(|address| if let [Segment::Mesh(mesh)] = address.segments() { Some((*mesh, self.mesh(*mesh).connected()?.0)) } else { None })
    }

    pub(crate) fn mesh_accounts(&self) -> BTreeMap<Uuid, &network::Mesh> {
        let requested = self.membership_requests().filter(|(.., request)| request.address.is_none()).map(|(_, id, request)| (id, &request.mesh));
        let connected = self.connected_meshes().filter_map(|(id, configuration)| if let MeshConfiguration::Account(mesh) = configuration { Some((id, mesh)) } else { None });
        requested.chain(connected).collect()
    }

    pub(crate) fn callers_through(&self, is_left: impl Fn(&Address, &IpAddr) -> bool) -> BTreeSet<&Address> {
        self.running_paths().filter(|(_, host, path)| path.route.opening().is_some_and(|(address, _)| is_left(host, &address))).map(|(caller, ..)| caller).collect()
    }
}

// --- [MEMBERSHIPS]

pub(crate) fn enrollment(address: &Address, client: &Client) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{address} {}", client.host_key().fingerprint(HashAlg::Sha256)).as_bytes()) }

impl RecordedMesh<'_> {
    async fn presence(self, network: &Mesh, request: &MembershipRequest, machine: &Name, client: &Client) -> (Address, ObservedState) {
        let address = Address::from(StepKind::Membership(machine, &self.id));
        let (joined, enrolled) = (self.member(machine), enrollment(&address, client));
        let displaces = || self.state.displaced(machine, self.id, request, enrolled).next().is_some();
        let observed = match (network.observe(&client.clone().into(), joined.map_or(enrolled, |joined| joined.request)).await, joined) {
            (Err(error @ MeshError::Detached { reason: Detachment::Elsewhere(_), .. }), _) if !displaces() => ObservedState::Unread(Report::new(error).to_string()),
            (Err(MeshError::Detached { reason: Detachment::Absent | Detachment::Elsewhere(_), .. }), _) | (Ok(_) | Err(MeshError::Detached { .. } | MeshError::Exposed { source: None, .. }), None) =>
                ObservedState::Absent,
            (Err(MeshError::Detached { .. }), Some(_)) => ObservedState::Differs(nebts! { "connection".to_owned() }),
            (Err(MeshError::Exposed { source: None, .. }), Some(_)) => ObservedState::Differs(nebts! { "isolation".to_owned() }),
            (Err(error), _) => ObservedState::Unread(Report::new(error).to_string()),
            (Ok(found), Some(JoinedMesh { membership, .. })) => {
                let differences =
                    [("member", found.member.identity != membership.member.identity), ("interface", found.interface != membership.interface), ("addresses", found.addresses != membership.addresses)];
                differences.into_iter().filter(|(_, differs)| *differs).map(|(field, _)| field.to_owned()).collect::<BTreeSet<_>>().into()
            }
        };
        (address, observed)
    }
}

pub(crate) fn require_told(unheard: BTreeMap<String, MeshError>, changed: Option<&Name>) -> Result<BTreeSet<String>, DeploymentError> {
    let is_required = |(member, error): &(String, MeshError)| match changed {
        Some(changed) => changed.as_ref() == member.as_str(),
        None => !matches!(error, MeshError::Unreachable { .. }),
    };
    let (failed, silent): (Vec<_>, Vec<_>) = unheard.into_iter().partition(is_required);
    silent.iter().for_each(|(member, error)| tracing::warn!(%member, error = %Report::new(error), "does not know yet who is in its mesh, and hears it from the next apply that reaches it"));
    DeploymentError::all(failed.into_iter().map(|(member, error)| DeploymentError::from(error).during(format!("tell `{member}` who is in its mesh"))))?;
    Ok(silent.into_iter().map(|(member, _)| member).collect())
}

// --- [ACCESS]

impl Operator<'_> {
    pub(crate) fn connections(&self, mesh: RecordedMesh<'_>, stays: impl Fn(&Name) -> bool) -> BTreeSet<Connection> {
        const COPIES: Protocol = Protocol::Tcp(Ports::new(*LASTING.start(), *LASTING.end()).unwrap());
        let own = mesh.members().flat_map(|(_, joined)| joined.membership.addresses.iter().copied()).collect::<BTreeSet<_>>();
        let members = mesh.members().filter(|(name, _)| stays(name) && mesh.is_member(name)).map(|(name, joined)| (name, &joined.membership)).collect_vec();
        let admitted = members.iter().flat_map(|&(name, Membership { member, addresses, .. })| {
            let published = mesh.state.rules_on(name).flat_map(|(_, rules)| &rules.policy.published).filter(|(socket, sources)| addresses.contains(&socket.ip()) && !sources.is_empty());
            let (ports, sources): (Vec<_>, Vec<_>) = published.map(|(socket, sources)| (socket.port(), sources)).unzip();
            let machine = self.declared_machine(name, mesh.state);
            let login = machine.and_then(|machine| Some(machine.reach().login()?.port.get()));
            let ports = ports.into_iter().chain(login).map(|port| Protocol::Tcp(port.into())).filter(|protocol| !COPIES.covers(*protocol)).chain([COPIES]).collect_vec();
            let others = members.iter().map(|(_, other)| &other.member.identity).filter(|other| **other != member.identity).cloned().map(Caller::Member);
            let foreign = sources.into_iter().flatten().map(|source| (source.range, source.range.addr())).filter(|(range, address)| *range == IpNet::from(*address) && !own.contains(address));
            let called = others.cartesian_product(ports).chain(foreign.map(|(_, address)| (Caller::At(address), COPIES)));
            let clusters = machine.into_iter().flat_map(|machine| mesh.state.node_policies(&self.environment.clusters, &machine.id));
            let nodes = clusters.flat_map(|(policy, nodes)| {
                let fixed = policy.admissions.into_iter().filter(|rule| !COPIES.covers(rule.protocol));
                let caller = |rule: &IngressRule| members.iter().find(|(name, _)| nodes.get(*name).is_some_and(|node| node.address == rule.source.addr()));
                fixed.filter_map(|rule| Some((Caller::Member(caller(&rule)?.1.member.identity.clone()), rule.protocol))).collect_vec()
            });
            called.chain(nodes).map(|(from, protocol)| Connection { from, to: member.identity.clone(), protocol }).collect_vec()
        });
        admitted.collect()
    }
}

impl Claimed<'_> {
    pub(crate) async fn settle_connections(&self, machine: &Name) -> Result<(), DeploymentError> {
        let state = self.state();
        for (id, connected) in state.connected_meshes().filter(|(id, _)| state.mesh(*id).is_member(machine)) {
            let MeshConfiguration::Account(connected) = connected else { continue };
            let mesh = self.mesh().filter(|declared| declared.to_string() == connected.to_string()).unwrap_or(connected);
            let mut admitted = self.shared.meshes.lock().await;
            let connections = self.connections(self.state().mesh(id), |_| true);
            if admitted.get(&id).is_none_or(|(known, _)| *known != connections) {
                let admitting = self.beside([Address::from(Segment::Mesh(id))], async |claimed| claimed.admit_members(id, mesh, |_| true).await);
                let external = Box::pin(admitting).await?;
                admitted.insert(id, (connections, external));
            }
        }
        Ok(())
    }

    pub(crate) async fn admit_members(&self, id: Uuid, declared: &network::Mesh, stays: impl Fn(&Name) -> bool) -> Result<Option<Note>, DeploymentError> {
        let (account, state) = (self.accounts.mesh(declared).await?, Context::state(self).await?);
        self.claim.admit().await?;
        Ok(external(declared, account.reconcile(id, &self.connections(state.mesh(id), stays)).await?))
    }

    pub(crate) async fn close_deserted_meshes(&self) -> Vec<DeploymentError> {
        let state = self.state();
        let joined = state.membership_requests().map(|(_, mesh, _)| mesh).collect::<BTreeSet<_>>();
        let deserted = state.connected_meshes().filter(|(id, _)| !joined.contains(id)).map(|(id, configuration)| (id, Address::from(Segment::Mesh(id)), configuration));
        let closing = deserted.filter(|(_, address, _)| self.claim.writes(address)).map(async |(id, address, configuration)| {
            if let MeshConfiguration::Account(declared) = configuration {
                self.admit_members(id, declared, |_| false).await?;
            }
            Ok::<_, DeploymentError>(self.claim.forget(&address).await?)
        });
        join_all(closing).await.into_iter().filter_map(Result::err).collect()
    }
}

fn external(mesh: &network::Mesh, Rules { missing, external, .. }: Rules) -> Option<Note> {
    let ExternalPolicy { link, additions } = external.filter(|_| !missing.is_empty())?;
    Some(Note::ExternalPolicy { mesh: mesh.to_string(), link, additions })
}
