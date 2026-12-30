use core::iter;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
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
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::network;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::Project;
use zirbana_docker::ports::LASTING;
use zirbana_firewall::{Admission, Manager};
use zirbana_mesh_networks::access::{Connection, ExternalPolicy, Protocol, Rules};
use zirbana_mesh_networks::wireguard::{self, Member, Network, PublicKey, Settings};
use zirbana_mesh_networks::{Departure, Membership, Mesh, MeshError, Presence};
use zirbana_reachability::networks::{Attachment, Host, NetworkIdentity};
use zirbana_ssh::Client;
use zirbana_ssh::keys::HashAlg;

use crate::accounts::Accounts;
use crate::accounts::providers::MeshAccount;
use crate::changes::machine_address;
use crate::changes::observation::ObservedState;
use crate::errors::unsupported_by;
use crate::host::ownership;
use crate::network::connectivity::Connectivity;
use crate::plan::inventory::each;
use crate::plan::notes::Note;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::work::meshes::{ConnectedMesh, JoinedMesh, MembershipRequest, MeshConfiguration, MeshHost, MeshOpening, WireguardNetwork};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATIONS]

#[derive(Debug, Clone)]
pub(crate) struct DeclaredMesh {
    pub id: Uuid,
    pub mesh: network::Mesh,
    pub configuration: MeshConfiguration,
    pub requests: BTreeMap<Id<{ Kind::Machine }>, MembershipRequest>,
    pub joining: BTreeSet<Id<{ Kind::Machine }>>,
}

impl DeclaredMesh {
    pub(crate) fn new(
        (project, mesh, environment): (&Project, &network::Mesh, &Environment),
        state: &Snapshot,
        reported: impl IntoIterator<Item = IpNet>,
        is_changed: impl Fn(&Id<{ Kind::Machine }>) -> bool,
    ) -> Result<Self, DeploymentError> {
        let name = mesh.to_string();
        let recorded = state.membership_requests().find_map(|(_, id, request)| (request.mesh().to_string() == name).then_some(id));
        let id = recorded.unwrap_or_else(|| Uuid::new_v5(&ownership::owner(project), name.as_bytes()));
        let belongs = |machine: &Machine| match state.availability(machine) {
            Availability::Absent => false,
            Availability::Off { .. } | Availability::Lost { .. } => state.enrollments(machine.id.name()).any(|(mesh, ..)| mesh == id),
            Availability::Ordered { .. } | Availability::Active | Availability::Cordoned { .. } => true,
        };
        let machines = environment.hosts().filter(|machine| belongs(machine)).map(|machine| machine.id.clone()).collect::<BTreeSet<_>>();
        let (configuration, requests): (_, BTreeMap<_, _>) = match mesh {
            network::Mesh::Netbird(_) | network::Mesh::Tailscale(_) => {
                let requests = machines.into_iter().map(|machine| (machine, MembershipRequest::Account(mesh.clone())));
                (MeshConfiguration::Account(mesh.clone()), requests.collect())
            }
            network::Mesh::Wireguard(declared) => {
                let network = WireguardNetwork::assigned((id, declared), machines, state, (&occupied(environment), reported)).map_err(|reason| unsupported_by(environment.id.name(), reason))?;
                let requests = network.members.iter().map(|(machine, &address)| (machine.clone(), MembershipRequest::Wireguard { range: network.range, address }));
                (MeshConfiguration::Wireguard(network.clone()), requests.collect())
            }
        };
        let joining = requests.keys().filter(|machine| is_changed(machine) && !state.is_down(machine.name())).cloned().collect();
        Ok(Self { id, mesh: mesh.clone(), configuration, requests, joining })
    }

    pub(crate) fn widens(&self, connectivity: &Connectivity<'_>) -> bool {
        match (&self.configuration, connectivity.state.mesh(self.id)) {
            (MeshConfiguration::Account(mesh), Some((_, ConnectedMesh::Rules(recorded)))) =>
                openings(connectivity, (self.id, mesh)).iter().any(|(machine, opening)| recorded.get(machine).is_none_or(|known| known.joined(opening) != *known)),
            (MeshConfiguration::Account(_) | MeshConfiguration::Wireguard(_), _) => false,
        }
    }

    pub(crate) fn is_served(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool {
        let request = self.requests.get(machine).zip(state.membership(machine.name(), self.id));
        request.is_some_and(|(request, joined)| !request.addresses(&joined.membership).is_empty())
    }

    pub(crate) const fn range(&self) -> IpNet {
        const SHARED: IpNet = IpNet::V4(Ipv4Net::new_assert(Ipv4Addr::new(100, 64, 0, 0), 10));
        match &self.configuration {
            MeshConfiguration::Account(_) => SHARED,
            MeshConfiguration::Wireguard(network) => IpNet::V4(network.range),
        }
    }

    pub(crate) async fn observe(
        &self,
        (accounts, environment, bound): (&Accounts, &Environment, NonZero<usize>),
        (hosts, reached): (&BTreeMap<Id<{ Kind::Machine }>, MeshHost>, &BTreeMap<Id<{ Kind::Machine }>, Client>),
        state: &Snapshot,
    ) -> Result<(Vec<(Address, ObservedState)>, Vec<Note>), DeploymentError> {
        let ObservedNetwork { mesh, differences, notes } = match &self.configuration {
            MeshConfiguration::Account(mesh) => self.observe_rules(accounts.mesh(mesh).await?, state).await?,
            MeshConfiguration::Wireguard(declared) => self.observe_peers(declared, (hosts, reached), state, bound).await?,
        };
        let members = reached.iter().filter(|(machine, _)| self.requests.contains_key(*machine));
        let members = each(members, bound, async |(machine, client)| {
            let address = machine_address(machine.name(), Some(Segment::Mesh(self.id)));
            let displaces = self.requests.get(machine).is_some_and(|request| state.displaced(machine.name(), (self.id, request), enrollment(&address, client)).next().is_some());
            let observed = match presence(&mesh, (&address, client), state.membership(machine.name(), self.id)).await {
                Ok(observed) => observed,
                Err(MeshError::Elsewhere { .. }) if displaces => ObservedState::Absent,
                Err(error) => ObservedState::Unread(Report::new(error).to_string()),
            };
            (address, observed)
        });
        let members = members.await;
        let is_settled = members.iter().all(|(_, observed)| *observed == ObservedState::Current);
        let differences = differences.into_iter().chain((!is_settled).then_some("members")).map(str::to_owned).collect::<BTreeSet<_>>();
        let connected = if state.mesh(self.id).is_some() { differences.into() } else { ObservedState::Absent };
        let clusters = environment.clusters.iter().filter_map(|cluster| Some((&cluster.id, cluster.k3s()?)));
        let taken = clusters.flat_map(|(cluster, k3s)| [k3s.pods, k3s.services].map(|range| (cluster, range))).filter(|(_, range)| network::overlap(&self.range(), &IpNet::V4(*range)));
        let overlapping = taken.map(|(cluster, range)| Note::OverlappingRange { mesh: self.mesh.to_string(), cluster: cluster.into(), range });
        Ok((members.into_iter().chain([(Segment::Mesh(self.id).into(), connected)]).collect(), notes.into_iter().chain(overlapping).collect()))
    }

    async fn observe_rules(&self, account: MeshAccount, state: &Snapshot) -> Result<ObservedNetwork, DeploymentError> {
        let recorded = state.mesh(self.id).and_then(|(_, connected)| if let ConnectedMesh::Rules(openings) = connected { Some(openings) } else { None });
        let comparing = recorded.map(|openings| account.compare((self.id, state), openings));
        let rules = OptionFuture::from(comparing).await.transpose()?.unwrap_or_default();
        let differences = (!rules.missing.is_empty() || !rules.obsolete.is_empty()).then_some("rules").into_iter().collect();
        let wider = (!rules.wider.is_empty()).then(|| Note::WiderRules { mesh: self.mesh.to_string(), rules: rules.wider.clone() });
        let notes = self.prerequisites(&account.mesh).await?.into_iter().chain(external(&self.mesh, rules)).chain(wider).collect();
        Ok(ObservedNetwork { mesh: account.mesh, differences, notes })
    }

    async fn observe_peers(
        &self,
        declared: &WireguardNetwork,
        (hosts, reached): (&BTreeMap<Id<{ Kind::Machine }>, MeshHost>, &BTreeMap<Id<{ Kind::Machine }>, Client>),
        state: &Snapshot,
        bound: NonZero<usize>,
    ) -> Result<ObservedNetwork, DeploymentError> {
        let recorded = state.wireguard(self.id).map_or_default(|(_, hosts)| hosts.clone());
        let is_moved = hosts.iter().any(|(machine, host)| recorded.get(machine) != Some(host));
        let known = recorded.into_iter().chain(hosts.clone()).collect::<BTreeMap<_, _>>();
        let machines = reached.iter().map(|(machine, client)| (machine.clone(), client.clone().into())).collect();
        let (ranges, keys) = (declared.ranges(self.id, state), state.mesh_keys(self.id)?);
        let network = declared.network((self.id, ranges.clone()), &known, state, &machines)?;
        let hearing = reached.keys().map(Id::name).filter(|machine| keys.contains_key(*machine));
        let hearing = each(hearing, bound, async |machine| {
            let expected = network.peers(machine.as_ref()).into_keys().filter_map(|peer| keys.iter().find(|(member, _)| member.as_ref() == peer)).map(|(_, key)| *key).collect::<BTreeSet<_>>();
            network.contacts(machine.as_ref()).await.is_ok_and(|contacts| contacts.into_keys().collect::<BTreeSet<_>>() == expected)
        });
        let is_heard = hearing.await.into_iter().all(|is_heard| is_heard);
        let is_connected = network.unreached(Duration::ZERO).await.is_empty();
        let differences = [("hosts", is_moved), ("peers", !is_heard), ("connections", !is_connected)].into_iter().filter(|(_, differs)| *differs).map(|(field, _)| field);

        // --- [NOTES]

        let located = declared.among(|machine| known.contains_key(machine));
        let addressed = located.network((self.id, ranges), &known, state, &machines)?;
        let pairs = addressed.relayed().filter_map(|(_, pair)| pair.try_map(|member| located.address(member))).collect_vec();
        let relayed = declared.relay.as_ref().filter(|_| !pairs.is_empty()).map(|relay| Note::RelayedTraffic { relay: relay.into(), pairs });
        let closed = located.closed_ports((&addressed, Duration::ZERO), (&machines, &keys), bound).await;
        let notes = self.prerequisites(&addressed.into()).await?.into_iter().chain(relayed).chain(closed).collect();
        Ok(ObservedNetwork { mesh: network.into(), differences: differences.collect(), notes })
    }

    async fn prerequisites(&self, mesh: &Mesh) -> Result<Option<Note>, MeshError> {
        let needs = mesh.prerequisites().await?.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
        Ok((!needs.is_empty()).then(|| Note::MeshPrerequisites { mesh: self.mesh.to_string(), needs }))
    }
}

struct ObservedNetwork {
    mesh: Mesh,
    differences: Vec<&'static str>,
    notes: Vec<Note>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADDRESSES]

impl WireguardNetwork {
    fn assigned(
        (id, declared): (Uuid, &network::Wireguard),
        machines: BTreeSet<Id<{ Kind::Machine }>>,
        state: &Snapshot,
        (occupied, reported): (&BTreeSet<IpNet>, impl IntoIterator<Item = IpNet>),
    ) -> Result<Self, String> {
        let requested = state.membership_requests().filter_map(|(.., request)| if let MembershipRequest::Wireguard { range, .. } = request { Some(*range) } else { None });
        let current = state.wireguard(id).map(|(network, _)| network.range).into_iter().chain(requested).collect_vec();
        let is_free = |range: &Ipv4Net| occupied.iter().all(|other| !network::overlap(other, &IpNet::V4(*range)));
        let range = declared.range.or_else(|| current.iter().copied().find(is_free));
        let range = range.or_else(|| wireguard::free_range(id, &occupied.iter().copied().chain(reported).collect())).or_else(|| current.first().copied());
        let range = range.ok_or("its machines and networks use every private range. State one as `range` of its mesh")?;
        let members = machines.iter().map(|machine| member(machine, None));
        let network = Network::new(Settings { id, ranges: NEBTreeSet::new(range), port: declared.port, mtu: declared.mtu }, members, &state.assigned_addresses(id)).map_err(|full| full.to_string())?;
        let assigned = |machine: &Id<{ Kind::Machine }>| network.addresses().get(machine.name().as_ref())?.iter().copied().find(|address| range.contains(address));
        let members = machines.into_iter().filter_map(|machine| assigned(&machine).map(|address| (machine, address))).collect();
        Ok(Self { range, port: declared.port, mtu: declared.mtu, relay: declared.relay.clone(), members })
    }

    pub(crate) fn among(&self, is_member: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Self {
        Self { members: self.members.iter().filter(|(machine, _)| is_member(machine)).map(|(machine, &address)| (machine.clone(), address)).collect(), ..self.clone() }
    }

    fn address(&self, member: &str) -> Option<Address> { self.members.keys().find(|machine| machine.name().as_ref() == member).map(Address::from) }

    pub(crate) fn ranges(&self, id: Uuid, state: &Snapshot) -> NEBTreeSet<Ipv4Net> {
        let joined = state.present_memberships(id).flat_map(|(_, joined)| &joined.membership.ranges);
        let former = joined.filter_map(|range| if let IpNet::V4(range) = range { Some(*range) } else { None });
        nonempty_collections::iter::once(self.range).chain(former).collect()
    }

    pub(crate) fn network(
        &self,
        (id, ranges): (Uuid, NEBTreeSet<Ipv4Net>),
        hosts: &BTreeMap<Id<{ Kind::Machine }>, MeshHost>,
        state: &Snapshot,
        reached: &BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine>,
    ) -> Result<Network, DeploymentError> {
        let keys = state.mesh_keys(id)?;
        let members = self.members.keys().map(|machine| Member {
            key: keys.get(machine.name()).copied(),
            machine: reached.get(machine).cloned(),
            relays: self.relay.as_ref() == Some(machine),
            ..member(machine, hosts.get(machine))
        });
        Network::new(Settings { id, ranges, port: self.port, mtu: self.mtu }, members, &state.assigned_addresses(id)).map_err(|full| DeploymentError::foreign(FailureClass::Refused, full))
    }

    pub(crate) async fn closed_ports(
        &self,
        (network, within): (&Network, Duration),
        (machines, keys): (&BTreeMap<Id<{ Kind::Machine }>, zirbana_machine::Machine>, &BTreeMap<&Name, PublicKey>),
        bound: NonZero<usize>,
    ) -> Vec<Note> {
        let unreached = network.unreached(within).await;
        let has_joined = |member: &str| keys.keys().any(|joined| joined.as_ref() == member);
        let dialed = self.members.keys().filter_map(|machine| {
            let name: &str = machine.name().as_ref();
            let silent = unreached.get(name);
            let expected = network.callers(name).into_iter().filter(|caller| !(has_joined(name) && has_joined(caller)));
            let callers = silent.into_iter().flatten().copied().chain(expected).filter_map(|caller| self.address(caller)).collect::<BTreeSet<_>>();
            (!callers.is_empty()).then_some((machine, callers, silent.is_some()))
        });
        let closed = each(dialed.collect_vec(), bound, async |(machine, callers, is_silent)| {
            let manager = OptionFuture::from(machines.get(machine).map(Manager::active)).await.and_then(|read| read.ok().flatten());
            (is_silent || manager.is_some()).then(|| Note::ClosedPort { machine: machine.into(), port: self.port, callers, manager: manager.map(|manager| manager.to_string()) })
        });
        closed.await.into_iter().flatten().collect()
    }
}

fn member(machine: &Id<{ Kind::Machine }>, known: Option<&MeshHost>) -> Member {
    let id = machine.name().to_string();
    let host = known.map(|known| known.host.clone().identified(|host| host.root().try_as_machine_ref().map_or_else(|| host.to_string(), Name::to_string)));
    let host = host.unwrap_or_else(|| Host { id: id.clone(), addresses: BTreeSet::new(), egress: None, interfaces: Vec::new() });
    Member { host: Host { id, ..host }, public: known.map_or_default(|known| known.public.clone()), key: None, machine: None, .. }
}

impl MeshHost {
    pub(crate) fn new(host: &Host<Address>, public: &BTreeSet<IpAddr>) -> Self {
        let interfaces = host.interfaces.iter().filter(|interface| !matches!(interface.network.identity, Some(NetworkIdentity::Mesh(_)))).cloned().collect::<Vec<_>>();
        let addresses = interfaces.iter().filter_map(|interface| interface.attachment.address).collect();
        let public = public.iter().map(|&address| Attachment { range: address.into(), address: Some(address) }).collect();
        Self { host: Host { id: host.id.clone(), addresses, egress: host.egress.clone(), interfaces }, public }
    }
}

impl Snapshot {
    pub(crate) fn wireguard(&self, id: Uuid) -> Option<(&WireguardNetwork, &BTreeMap<Id<{ Kind::Machine }>, MeshHost>)> {
        match self.mesh(id)? {
            (MeshConfiguration::Wireguard(network), ConnectedMesh::Peers(hosts)) => Some((network, hosts)),
            (MeshConfiguration::Account(_) | MeshConfiguration::Wireguard(_), ConnectedMesh::Rules(_) | ConnectedMesh::Peers(_)) => None,
        }
    }

    pub(crate) fn admissions(&self, machine: &Id<{ Kind::Machine }>) -> BTreeSet<Admission> {
        let networks = self.left_meshes(None).filter_map(|(id, _)| Some((id, self.wireguard(id)?))).filter(|(_, (network, _))| network.members.contains_key(machine));
        let networks = networks.filter_map(|(id, (network, hosts))| network.network((id, NEBTreeSet::new(network.range)), hosts, self, &BTreeMap::new()).ok());
        networks.flat_map(|network| network.admissions(machine.name().as_ref())).collect()
    }

    pub(crate) fn left_memberships<'state>(&'state self, environment: &Environment, declared: Option<&DeclaredMesh>) -> impl Iterator<Item = (&'state Name, Uuid, &'state MembershipRequest)> {
        let is_declared = move |machine: &Name, mesh: Uuid| declared.is_some_and(|declared| declared.id == mesh) && environment.machines.iter().any(|declared| declared.id.name() == machine);
        self.membership_requests().unique_by(|&(machine, mesh, _)| (machine, mesh)).filter(move |&(machine, mesh, _)| !is_declared(machine, mesh))
    }

    pub(crate) fn left_meshes(&self, declared: Option<&DeclaredMesh>) -> impl Iterator<Item = (Uuid, &MeshConfiguration)> {
        let meshes = self.records.keys().filter_map(|address| if let [Segment::Mesh(mesh)] = address.segments() { Some(*mesh) } else { None });
        meshes.filter(move |mesh| declared.is_none_or(|declared| declared.id != *mesh)).filter_map(|mesh| Some((mesh, self.mesh(mesh)?.0)))
    }

    pub(crate) fn mesh_accounts(&self) -> BTreeMap<Uuid, &network::Mesh> {
        let requested = self.membership_requests().filter_map(|(_, id, request)| if let MembershipRequest::Account(mesh) = request { Some((id, mesh)) } else { None });
        let connected = self.left_meshes(None).filter_map(|(id, configuration)| if let MeshConfiguration::Account(mesh) = configuration { Some((id, mesh)) } else { None });
        requested.chain(connected).collect()
    }

    pub(crate) fn membership(&self, machine: &Name, mesh: Uuid) -> Option<&JoinedMesh> { self.outputs::<MembershipRequest>(&machine_address(machine, Some(Segment::Mesh(mesh)))) }

    pub(crate) fn present_memberships(&self, mesh: Uuid) -> impl Iterator<Item = (&Name, &JoinedMesh)> {
        self.memberships().filter(move |(machine, of, _)| *of == mesh && !self.is_down(machine)).map(|(machine, _, joined)| (machine, joined))
    }

    pub(crate) fn mesh_keys(&self, mesh: Uuid) -> Result<BTreeMap<&Name, PublicKey>, DeploymentError> {
        let joined = self.memberships().filter(|(_, of, _)| *of == mesh);
        joined.map(|(machine, _, joined)| Ok((machine, PublicKey::try_from(&joined.membership).map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))?))).collect()
    }

    pub(crate) fn mesh_addresses(&self, mesh: Uuid) -> BTreeSet<IpAddr> {
        self.memberships().filter(|(_, of, _)| *of == mesh).flat_map(|(.., joined)| joined.membership.addresses.iter().copied()).collect()
    }

    pub(crate) fn callers_through(&self, is_left: impl Fn(&Address, &IpAddr) -> bool) -> BTreeSet<&Address> {
        self.running_paths().filter(|(_, host, path)| path.route.opening().is_some_and(|opening| is_left(host, &opening.address))).map(|(caller, ..)| caller).collect()
    }
}

fn occupied(environment: &Environment) -> BTreeSet<IpNet> {
    let declared = environment.networks.iter().flat_map(|network| network.prefixes().chain(network.subnets.iter().flat_map(|subnet| &subnet.routes).map(|route| route.to)));
    let clusters = environment.clusters.iter().filter_map(Cluster::k3s).flat_map(|k3s| [k3s.pods, k3s.services]).map(IpNet::from);
    declared.chain(clusters).filter(|range| range.prefix_len() > 0).collect()
}

// --- [MEMBERSHIPS]

pub(crate) fn enrollment(address: &Address, client: &Client) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("{address} {}", client.host_key().fingerprint(HashAlg::Sha256)).as_bytes()) }

async fn presence(mesh: &Mesh, (address, client): (&Address, &Client), joined: Option<&JoinedMesh>) -> Result<ObservedState, MeshError> {
    let request = joined.map_or_else(|| enrollment(address, client), |joined| joined.request);
    Ok(match (mesh.observe(&client.clone().into(), request).await?, joined) {
        (Presence::Elsewhere { network }, _) => return Err(MeshError::Elsewhere { host: address.root().to_string(), network }),
        (Presence::Absent, _) | (_, None) => ObservedState::Absent,
        (Presence::Detached { .. }, Some(_)) => ObservedState::Differs(nebts! { "connection".to_owned() }),
        (Presence::Exposed(_), Some(_)) => ObservedState::Differs(nebts! { "isolation".to_owned() }),
        (Presence::Attached(found), Some(JoinedMesh { membership, .. })) => {
            let differences =
                [("member", found.member.identity != membership.member.identity), ("interface", found.interface != membership.interface), ("addresses", found.addresses != membership.addresses)];
            differences.into_iter().filter(|(_, differs)| *differs).map(|(field, _)| field.to_owned()).collect::<BTreeSet<_>>().into()
        }
    })
}

pub(crate) async fn leave(mesh: &Mesh, request: Uuid, membership: Option<&Membership>, client: Option<&Client>, needs_word: impl Fn(&str) -> bool) -> Result<BTreeSet<Uuid>, DeploymentError> {
    let machine = client.cloned().map(zirbana_machine::Machine::from);
    let Departure { unheard, shared_by } = match mesh.leave(request, membership, machine.as_ref()).await {
        Err(_) if client.is_some_and(|client| client.is_closed()) => mesh.leave(request, membership, None).await?,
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

pub(crate) fn openings(connectivity: &Connectivity<'_>, (id, mesh): (Uuid, &network::Mesh)) -> BTreeMap<Id<{ Kind::Machine }>, MeshOpening> {
    let Connectivity { environment, placement, state, own, .. } = connectivity;
    let identity = NetworkIdentity::Mesh(mesh.identity(own));
    let consumers = |machine: &Name| {
        let lent = placement.resources.instances.iter().filter(|instance| instance.hosting.runs_on(machine)).flat_map(|instance| state.leases_on(instance.name()));
        let interfaces = lent.flat_map(|(_, lease)| lease.sources()).flat_map(|(_, host)| &host.interfaces);
        interfaces.filter(|interface| interface.network.identity.as_ref() == Some(&identity)).filter_map(|interface| interface.attachment.address).collect()
    };
    let members = environment.machines.iter().filter_map(|machine| Some((machine, &state.membership(machine.id.name(), id)?.membership.addresses)));
    let opened = members.map(|(machine, addresses)| {
        let ssh = machine.reach().login().map(|login| login.port);
        let published = connectivity.openings(&machine.id).into_iter().filter(|opened| addresses.contains(&opened.address) && !opened.sources.is_empty() && !LASTING.contains(&opened.port.get()));
        (machine.id.clone(), MeshOpening { ports: ssh.into_iter().chain(published.map(|opened| opened.port)).collect(), consumers: consumers(machine.id.name()) })
    });
    opened.collect()
}

impl MeshAccount {
    async fn compare(&self, network: (Uuid, &Snapshot), openings: &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> Result<Rules, DeploymentError> {
        Ok(self.access.compare(network.0, &self.connections(network, openings).await?).await?)
    }

    pub(crate) async fn admit(&self, network: (Uuid, &Snapshot), mesh: &network::Mesh, openings: &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> Result<Option<Note>, DeploymentError> {
        Ok(external(mesh, self.access.reconcile(network.0, &self.connections(network, openings).await?).await?))
    }

    async fn connections(&self, (id, state): (Uuid, &Snapshot), openings: &BTreeMap<Id<{ Kind::Machine }>, MeshOpening>) -> Result<BTreeSet<Connection>, DeploymentError> {
        let is_shared = openings.values().any(|opening| !opening.consumers.is_empty());
        let peers = OptionFuture::from(is_shared.then(|| self.peers.discover().try_collect::<Vec<_>>())).await.transpose()?.unwrap_or_default();
        let peers = peers.iter().flat_map(|peer| peer.observed.addresses.iter().map(move |address| (address, &peer.identity))).collect::<BTreeMap<_, _>>();
        let members = openings.iter().filter(|(machine, _)| state.is_member(machine.name(), id));
        let members = members.filter_map(|(machine, opening)| Some((&state.membership(machine.name(), id)?.membership.member.identity, opening))).collect_vec();
        let connections = members.iter().flat_map(|&(to, opening)| {
            let ports = iter::once(LASTING).chain(opening.ports.iter().map(|port| port.get()..=port.get())).collect_vec();
            let own = members.iter().map(|&(from, _)| from).filter(|from| *from != to).cartesian_product(ports).collect_vec();
            let consumers = opening.consumers.iter().filter_map(|address| peers.get(address).copied()).map(|from| (from, LASTING));
            own.into_iter().chain(consumers).map(|(from, ports)| Connection { from: from.clone(), to: to.clone(), protocol: Protocol::Tcp, ports }).collect_vec()
        });
        Ok(connections.collect())
    }
}

fn external(mesh: &network::Mesh, Rules { missing, external, .. }: Rules) -> Option<Note> {
    let ExternalPolicy { link, additions } = external.filter(|_| !missing.is_empty())?;
    Some(Note::ExternalPolicy { mesh: mesh.to_string(), link, additions })
}
