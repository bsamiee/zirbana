use core::iter;
use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::TryStreamExt;
use futures::future::OptionFuture;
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
use zirbana_firewall::{Admission, Manager};
use zirbana_mesh_networks::access::{Caller, Connection, ExternalPolicy, Protocol, Rules};
use zirbana_mesh_networks::wireguard::{self, Evidence, Member, Network, PublicKey, Settings};
use zirbana_mesh_networks::{Departure, Detachment, Membership, Mesh, MeshError};
use zirbana_provisioning::desired::ObservedState;
use zirbana_reachability::networks::{Host, NetworkIdentity};
use zirbana_ssh::Client;
use zirbana_ssh::keys::HashAlg;

use crate::errors::unsupported_by;
use crate::host::each;
use crate::host::ownership;
use crate::network::connectivity::Connectivity;
use crate::operator::Operator;
use crate::plan::notes::Note;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MeshConfiguration, MeshHost, MeshOpening, RecordedMesh, WireguardNetwork};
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
        let recorded = state.membership_requests().find_map(|(_, id, request)| (request.mesh().to_string() == name).then_some(id));
        let id = recorded.unwrap_or_else(|| Uuid::new_v5(&ownership::owner(&self.project), name.as_bytes()));
        let belongs = |machine: &Machine| match state.availability(machine) {
            Availability::Absent => false,
            Availability::Off { .. } | Availability::Lost { .. } => state.enrollments(machine.id.name()).any(|enrollment| enrollment.mesh == id),
            Availability::Ordered { .. } | Availability::Active | Availability::Cordoned { .. } => true,
        };
        let members = self.environment.hosts().filter(|machine| belongs(machine)).map(|machine| machine.id.clone()).collect::<BTreeSet<_>>();
        let configuration = match mesh {
            network::Mesh::Netbird(_) | network::Mesh::Tailscale(_) => MeshConfiguration::Account(mesh.clone()),
            network::Mesh::Wireguard(declared) =>
                MeshConfiguration::Wireguard(self.wireguard_network(state.mesh(id), declared, &members, reported).map_err(|reason| unsupported_by(self.name(), reason))?),
        };
        let joining = members.iter().filter(|machine| is_changed(machine) && !state.is_down(machine.name())).cloned().collect();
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
        let requested = mesh.requests().filter_map(|(_, request)| if let MembershipRequest::Wireguard { range, .. } = request { Some(*range) } else { None });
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
    pub(crate) fn widens(&self, connectivity: &Connectivity<'_>) -> bool {
        match (&self.configuration, connectivity.state.mesh(self.id).openings()) {
            (MeshConfiguration::Account(mesh), Some(recorded)) => widened(recorded.clone(), &connectivity.mesh_openings(self.id, mesh)) != *recorded,
            (MeshConfiguration::Account(_) | MeshConfiguration::Wireguard(_), _) => false,
        }
    }

    pub(crate) fn request(&self, machine: &Id<{ Kind::Machine }>) -> Option<MembershipRequest> {
        match &self.configuration {
            MeshConfiguration::Account(mesh) => self.members.contains(machine).then(|| MembershipRequest::Account(mesh.clone())),
            MeshConfiguration::Wireguard(network) => network.members.get(machine).map(|&address| MembershipRequest::Wireguard { range: network.range, address }),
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

    async fn observe_rules(&self, network: Mesh, mesh: RecordedMesh<'_>) -> Result<ObservedNetwork, DeploymentError> {
        let rules = match mesh.openings() {
            Some(openings) => network.compare(mesh.id, &mesh.connections(&network, openings).await?).await?,
            None => Rules::default(),
        };
        let differences = (!rules.missing.is_empty() || !rules.obsolete.is_empty()).then_some("rules").into_iter().collect();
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
                host: known.map_or_else(|| Host::new(name), |known| known.host.clone().identified(named)),
            }
        })
    }

    pub(crate) fn admissions(&self) -> BTreeMap<String, BTreeSet<Admission>> { wireguard::admissions(self.members(&BTreeMap::new()), self.declared.port) }

    pub(crate) fn network(&self) -> Result<Network, DeploymentError> {
        let Self { mesh, declared: WireguardNetwork { port, mtu, .. }, ranges, .. } = self;
        let settings = Settings { id: mesh.id, ranges: ranges.clone(), port: *port, mtu: *mtu };
        Network::new(settings, self.members(&mesh.keys()?), &mesh.assigned_addresses()).map_err(|full| DeploymentError::foreign(FailureClass::Refused, full))
    }
}

impl<'state> RecordedMesh<'state> {
    pub(crate) fn peers(self, declared: WireguardNetwork, hosts: BTreeMap<Id<{ Kind::Machine }>, MeshHost>) -> Peers<'state> {
        let former = self.present().flat_map(|(_, joined)| &joined.membership.ranges).filter_map(|range| if let IpNet::V4(range) = range { Some(*range) } else { None });
        let ranges = nonempty_collections::iter::once(declared.range).chain(former).collect();
        Peers { mesh: self, declared, ranges, hosts, machines: BTreeMap::new() }
    }

    pub(crate) fn wireguard(self) -> Option<Peers<'state>> {
        match self.connected()? {
            (MeshConfiguration::Wireguard(network), ConnectedMesh::Peers(hosts)) => Some(self.peers(network.clone(), hosts.clone())),
            (MeshConfiguration::Account(_) | MeshConfiguration::Wireguard(_), ConnectedMesh::Rules(_) | ConnectedMesh::Peers(_)) => None,
        }
    }

    fn keys(self) -> Result<BTreeMap<&'state str, PublicKey>, DeploymentError> {
        self.members().map(|(machine, joined)| Ok((machine.as_ref(), PublicKey::try_from(&joined.membership).map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))?))).collect()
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
            MeshConfiguration::Account(account) => declared.observe_rules(self.accounts.mesh(account).await?, mesh).await?,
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

        // --- [NOTES]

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
    pub(crate) fn admissions(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Admission> {
        let (name, networks): (&str, _) = (machine.name().as_ref(), self.left_meshes(None).filter_map(|(id, _)| self.mesh(id).wireguard()));
        networks.filter_map(|peers| peers.admissions().remove(name)).flatten().collect()
    }

    pub(crate) fn left_meshes(&self, declared: Option<&DeclaredMesh>) -> impl Iterator<Item = (Uuid, &MeshConfiguration)> {
        let meshes = self.records.keys().filter_map(|address| if let [Segment::Mesh(mesh)] = address.segments() { Some(*mesh) } else { None });
        meshes.filter(move |mesh| declared.is_none_or(|declared| declared.id != *mesh)).filter_map(|mesh| Some((mesh, self.mesh(mesh).connected()?.0)))
    }

    pub(crate) fn mesh_accounts(&self) -> BTreeMap<Uuid, &network::Mesh> {
        let requested = self.membership_requests().filter_map(|(_, id, request)| if let MembershipRequest::Account(mesh) = request { Some((id, mesh)) } else { None });
        let connected = self.left_meshes(None).filter_map(|(id, configuration)| if let MeshConfiguration::Account(mesh) = configuration { Some((id, mesh)) } else { None });
        requested.chain(connected).collect()
    }

    pub(crate) fn callers_through(&self, is_left: impl Fn(&Address, &IpAddr) -> bool) -> BTreeSet<&Address> {
        self.running_paths().filter(|(_, host, path)| path.route.opening().is_some_and(|opening| is_left(host, &opening.address))).map(|(caller, ..)| caller).collect()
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

pub(crate) async fn leave(mesh: &Mesh, request: Uuid, membership: Option<&Membership>, client: Option<&Client>, needs_word: impl Fn(&str) -> bool) -> Result<BTreeSet<Uuid>, DeploymentError> {
    let machine = client.cloned().map(zirbana_machine::Machine::from);
    let Departure { unheard, shared_by } = match mesh.leave(request, membership, machine.as_ref()).await {
        Err(_) if client.is_some_and(Client::is_closed) => mesh.leave(request, membership, None).await?,
        departure => departure?,
    };
    let admitting = unheard.into_iter().filter(|(member, _)| membership.is_some() && needs_word(member));
    DeploymentError::all(admitting.map(|(member, error)| DeploymentError::from(error).during(format!("tell `{member}`, which still admits it, that a machine left their mesh"))))?;
    Ok(shared_by)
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

impl Connectivity<'_> {
    pub(crate) fn mesh_openings(&self, id: Uuid, mesh: &network::Mesh) -> BTreeMap<Id<{ Kind::Machine }>, MeshOpening> {
        let identity = NetworkIdentity::Mesh(mesh.identity(&self.own_address()));
        let consumers = |machine: &Name| {
            let lent = self.placement.resources.instances.iter().filter(|instance| instance.hosting.runs_on(machine)).flat_map(|instance| self.state.leases_on(instance.name()));
            let interfaces = lent.flat_map(|(_, lease)| lease.sources()).flat_map(|(_, host)| &host.interfaces);
            interfaces.filter(|interface| interface.network.identity.as_ref() == Some(&identity)).filter_map(|interface| interface.attachment.address).collect()
        };
        let members = self.environment.machines.iter().filter_map(|machine| Some((machine, &self.state.mesh(id).member(machine.id.name())?.membership.addresses)));
        let opened = members.map(|(machine, addresses)| {
            let ssh = machine.reach().login().map(|login| login.port);
            let published = self.openings(&machine.id).into_iter().filter(|(opened, sources)| addresses.contains(&opened.ip()) && !sources.is_empty() && !LASTING.contains(&opened.port()));
            (machine.id.clone(), MeshOpening { ports: ssh.into_iter().chain(published.filter_map(|(opened, _)| opened.port().try_into().ok())).collect(), consumers: consumers(machine.id.name()) })
        });
        opened.collect()
    }
}

impl RecordedMesh<'_> {
    pub(crate) async fn admit(self, network: &Mesh, declared: &network::Mesh, openings: &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> Result<Option<Note>, DeploymentError> {
        Ok(external(declared, network.reconcile(self.id, &self.connections(network, openings).await?).await?))
    }

    async fn connections(self, network: &Mesh, openings: &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> Result<BTreeSet<Connection<Caller>>, DeploymentError> {
        let is_shared = openings.values().any(|opening| !opening.consumers.is_empty());
        let peers = OptionFuture::from(network.peers().filter(|_| is_shared).map(|peers| peers.discover().try_collect::<Vec<_>>())).await.transpose()?.unwrap_or_default();
        let peers = peers.iter().flat_map(|peer| peer.observed.addresses.iter().map(move |address| (address, &peer.identity))).collect::<BTreeMap<_, _>>();
        let members = openings.iter().filter(|(machine, _)| self.is_member(machine.name()));
        let members = members.filter_map(|(machine, opening)| Some((&self.member(machine.name())?.membership.member.identity, opening))).collect_vec();
        let connections = members.iter().flat_map(|&(to, opening)| {
            let ports = iter::once(LASTING).chain(opening.ports.iter().map(|port| port.get()..=port.get())).collect_vec();
            let own = members.iter().map(|&(from, _)| from).filter(|from| *from != to).cartesian_product(ports).collect_vec();
            let consumers = opening.consumers.iter().filter_map(|address| peers.get(address).copied()).map(|from| (from, LASTING));
            let admitted = own.into_iter().chain(consumers).map(|(from, ports)| {
                let (first_port, last_port) = ports.into_inner();
                Connection { from: from.clone().into(), to: to.clone(), protocol: Protocol::Tcp, first_port, last_port }
            });
            admitted.collect_vec()
        });
        Ok(connections.collect())
    }
}

pub(crate) fn widened(recorded: BTreeMap<Id<{ Kind::Machine }>, MeshOpening>, current: &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> BTreeMap<Id<{ Kind::Machine }>, MeshOpening> {
    let joined = current.iter().map(|(machine, opening)| (machine.clone(), recorded.get(machine).map_or_else(|| opening.clone(), |known| known.joined(opening))));
    let joined = joined.collect_vec();
    recorded.into_iter().chain(joined).collect()
}

fn external(mesh: &network::Mesh, Rules { missing, external, .. }: Rules) -> Option<Note> {
    let ExternalPolicy { link, additions } = external.filter(|_| !missing.is_empty())?;
    Some(Note::ExternalPolicy { mesh: mesh.to_string(), link, additions })
}
