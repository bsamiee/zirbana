use core::error::Error;
use core::hash::Hash;
use core::net::{IpAddr, SocketAddr};
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::Timestamp;
use k8s_openapi::api::core::v1::NodeSystemInfo;
use nonempty_collections::NEVec;
use serde::{Deserialize, Deserializer, de};
use zirbana_firewall::Admission;
use zirbana_kubernetes::nodes::{self, Occupant, Readiness};

use crate::configuration::{Cluster, Join, Node, NodeName, Phase, ReservedOption, Role, Token, TokenHash};
use crate::members::{Activity, BootstrapKey, Database, Expiration, Host, Member, Started};
use crate::release::{InvalidVersion, Release, UnsupportedStep, Version};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone)]
pub struct Topology {
    pub mut(self) cluster: Cluster,
    pub mut(self) release: Release,
    pub(crate) members: Vec<Member>,
    founder: Option<NodeName>,
}

impl Topology {
    pub fn new(cluster: Cluster, release: Release, servers: NEVec<Node>, agents: Vec<Node>) -> Result<Self, InvalidTopology> {
        let founder = Some(servers.first().name.clone());
        let nodes = iter::chain(servers.into_iter().map(|node| (Role::Server, node)), agents.into_iter().map(|node| (Role::Agent, node)));
        let members = nodes.map(|(role, node)| Ok(Member { role, configuration: cluster.configuration(&node)?, node })).collect::<Result<Vec<_>, ReservedOption>>()?;
        let repeated = members.iter().map(|member| &member.node.name).duplicates().next().cloned();
        repeated.map_or(Ok(()), |name| Err(InvalidTopology::Repeated(name)))?;
        (release.version >= Version::OLDEST).ok_or(InvalidTopology::TooOld(release.version))?;
        Ok(Self { cluster, release, members, founder })
    }

    pub fn founded(self) -> Self { Self { founder: None, ..self } }

    pub fn without(mut self, node: &NodeName) -> Option<Self> {
        self.members.retain(|member| member.node.name != *node);
        let first = self.servers().next()?.clone();
        Some(Self { founder: self.founder.map(|_| first), ..self })
    }

    pub fn admissions(&self, node: &NodeName) -> BTreeSet<Admission> {
        let others = self.members.iter().filter(|member| member.node.name != *node).map(|member| (member.role, &member.node));
        self.role(node).map_or_default(|role| self.cluster.admissions(role, others))
    }

    pub fn revision(&self, node: &NodeName) -> Option<&str> { self.member(node).map(|member| member.configuration.revision.as_str()) }

    pub(crate) fn member(&self, node: &NodeName) -> Option<&Member> { self.members.iter().find(|member| member.node.name == *node) }

    pub(crate) fn role(&self, node: &NodeName) -> Option<Role> { self.member(node).map(|member| member.role) }

    pub(crate) fn servers(&self) -> impl Iterator<Item = &NodeName> { self.members.iter().filter(|member| member.role == Role::Server).map(|member| &member.node.name) }

    pub(crate) fn is_current(&self, node: &NodeName, host: &Host) -> bool {
        let is_declared = |token: &Token| token.hash() == self.cluster.token.hash();
        let is_started = |started: &Started| started.release == Ok(self.release.version) && Some(started.revision.as_str()) == self.revision(node) && is_declared(&started.token);
        host.started.as_ref().is_some_and(is_started) && host.configured.as_ref().is_some_and(is_declared) && (host.activity != Activity::Running || host.token.as_ref().is_none_or(is_declared))
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum InvalidTopology {
    #[error("node `{0}` is declared more than once")]
    Repeated(NodeName),
    #[error("K3s {0} does not say when its certificates end, so nobody could renew them in time. Take {oldest} or a newer release", oldest = Version::OLDEST)]
    TooOld(Version),
    #[error(transparent)]
    Reserved(#[from] ReservedOption),
}

// --- [QUORUM]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quorum {
    pub voters: usize,
}

impl Quorum {
    pub const fn needed(self) -> usize { self.voters / 2 + 1 }

    pub const fn tolerated(self) -> usize { self.voters.saturating_sub(self.needed()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposure<Domain> {
    pub quorum: Quorum,
    pub fatal: BTreeMap<Domain, BTreeSet<NodeName>>,
    pub unknown: BTreeSet<NodeName>,
}

impl<Domain: Hash + Ord> Exposure<Domain> {
    pub fn new(servers: impl IntoIterator<Item = (NodeName, Option<Domain>)>) -> Self {
        let (unknown, known): (BTreeSet<_>, Vec<_>) = servers.into_iter().partition_map(|(node, domain)| match domain {
            None => Either::Left(node),
            Some(domain) => Either::Right((domain, node)),
        });
        let quorum = Quorum { voters: unknown.len() + known.len() };
        let domains = known.into_iter().into_grouping_map().collect::<BTreeSet<_>>();
        Self { quorum, fatal: domains.into_iter().filter(|(_, nodes)| nodes.len() > quorum.tolerated()).collect(), unknown }
    }
}

// --- [OBSERVATION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct System {
    pub machine_id: Option<String>,
    pub boot_id: Option<String>,
    pub uuid: Option<String>,
}

impl System {
    fn is_host_of(&self, node: &NodeSystemInfo) -> bool {
        let is_same = |observed: Option<&str>, reported: &str| observed.is_some_and(|observed| observed.eq_ignore_ascii_case(reported));
        is_same(self.machine_id.as_deref(), &node.machine_id) && (is_same(self.boot_id.as_deref(), &node.boot_id) || is_same(self.uuid.as_deref(), &node.system_uuid))
    }
}

#[derive(Debug, Clone)]
pub enum Installation {
    None(System),
    K3s(Box<Host>),
}

impl Installation {
    pub fn host(&self) -> Option<&Host> {
        match self {
            Self::None(_) => None,
            Self::K3s(host) => Some(host),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Cordon {
    Convergence,
    Maintenance,
}

#[derive(Debug, Clone)]
pub struct Registration {
    pub node: nodes::Node,
    pub cordon: Option<Cordon>,
    pub occupants: Option<Vec<Occupant>>,
    pub volumes: BTreeSet<String>,
}

impl Registration {
    fn is_ready(&self) -> bool { self.node.readiness == Readiness::Ready }

    fn is_vacant(&self) -> bool { self.occupants.as_ref().is_some_and(Vec::is_empty) }

    fn is_drained(&self) -> bool { !self.node.is_schedulable && self.is_vacant() }

    fn is_withdrawn(&self) -> bool { self.node.is_out_of_service || self.cordon == Some(Cordon::Convergence) }

    fn version(&self) -> Result<Option<Version>, InvalidVersion> { Some(&self.node.system.kubelet_version).filter(|version| !version.is_empty()).map(|version| version.parse()).transpose() }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EtcdMember {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "peerURLs", deserialize_with = "peer_address")]
    pub address: IpAddr,
    #[serde(default)]
    pub is_learner: bool,
}

impl EtcdMember {
    pub fn node(&self) -> Option<NodeName> { NodeName::of_member(&self.name) }
}

fn peer_address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<IpAddr, D::Error> {
    let peers = Vec::<String>::deserialize(deserializer)?;
    let peer = peers.iter().find_map(|peer| peer.strip_prefix("https://")?.parse::<SocketAddr>().ok());
    peer.map(|peer| peer.ip()).ok_or_else(|| de::Error::custom("a member of etcd states no IP address for its peers"))
}

#[derive(Debug, Clone)]
pub struct Voter {
    pub member: EtcdMember,
    pub is_ready: bool,
}

#[derive(Debug, Clone)]
pub struct ControlPlane {
    pub voters: BTreeMap<NodeName, Voter>,
    pub joining: Vec<EtcdMember>,
    pub others: BTreeSet<NodeName>,
    pub nodes: BTreeMap<NodeName, Registration>,
    pub renewals: BTreeMap<String, Timestamp>,
}

#[derive(Debug, Clone)]
pub struct Observation {
    pub hosts: BTreeMap<NodeName, Installation>,
    pub silent: BTreeSet<NodeName>,
    pub control_plane: Result<ControlPlane, Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Departure {
    Temporary,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Absence {
    Unnoticed,
    Interrupting,
}

impl Observation {
    pub fn absence(&self, node: &NodeName, departure: Departure) -> Result<Absence, Reason> {
        self.control_plane.as_ref().map_or(Ok(()), |control_plane| control_plane.led(&self.hosts))?;
        match (&self.control_plane, self.hosts.get(node).and_then(Installation::host)) {
            (_, Some(Host { role: Role::Agent, .. })) => Ok(Absence::Unnoticed),
            (Ok(control_plane), _) => control_plane.absence(node, departure),
            (Err(failure), _) => Err(Reason::NoQuorum { away: self.silent.clone(), failure: failure.clone() }),
        }
    }
}

impl ControlPlane {
    fn joining(&self, node: &NodeName) -> Option<&EtcdMember> { self.joining.iter().find(|member| member.node().as_ref() == Some(node)) }

    fn away(&self) -> BTreeSet<NodeName> { self.voters.iter().filter(|(_, voter)| !voter.is_ready).map(|(node, _)| node.clone()).collect() }

    fn led(&self, hosts: &BTreeMap<NodeName, Installation>) -> Result<(), Reason> {
        let servers = hosts.values().filter_map(Installation::host).filter(|host| host.role == Role::Server);
        let started = servers.filter_map(|host| Some(host.started.as_ref()?.at.as_second())).max();
        let leaderless = self.renewals.iter().filter(|(_, renewed)| Some(renewed.as_second()) <= started).map(|(controller, _)| controller.clone()).collect::<BTreeSet<_>>();
        leaderless.is_empty().ok_or(Reason::Leaderless(leaderless))
    }

    fn absence(&self, node: &NodeName, departure: Departure) -> Result<Absence, Reason> {
        let away = self.away().into_iter().filter(|other| other != node).collect::<BTreeSet<_>>();
        let others = self.voters.keys().filter(|other| *other != node).count();
        let quorum = match departure {
            Departure::Temporary => Quorum { voters: self.voters.len() },
            Departure::Final => Quorum { voters: others },
        };
        match (self.voters.get(node), self.joining.first(), departure) {
            (None, ..) if self.joining(node).is_none() => Ok(Absence::Unnoticed),
            (None | Some(Voter { is_ready: true, .. }), Some(member), _) => Err(Reason::Joining(member.node())),
            _ if others.saturating_sub(away.len()) >= quorum.needed() => Ok(Absence::Unnoticed),
            _ if !away.is_empty() => Err(Reason::Margin { node: node.clone(), away, quorum }),
            (.., Departure::Temporary) => Ok(Absence::Interrupting),
            (.., Departure::Final) => Err(Reason::Needed(node.clone())),
        }
    }

    fn gateway<'view>(&'view self, hosts: &'view BTreeMap<NodeName, Installation>, declared: &Token) -> Option<Gateway<'view>> {
        let host = |node: &NodeName| hosts.get(node).and_then(Installation::host);
        let ready = self.voters.iter().filter(|(_, voter)| voter.is_ready).map(|(node, voter)| (node, voter.member.address, host(node))).collect::<Vec<_>>();
        let has_quorum = ready.len() >= Quorum { voters: self.voters.len() }.needed();
        let key = ready.iter().filter_map(|(.., host)| (*host)?.database.store()?.key.as_ref()).max();
        let (node, server, host) = ready.into_iter().filter(|_| has_quorum).max_by_key(|(.., host)| host.map(|host| (host.accepts(declared), host.activity == Activity::Running)))?;
        let authority = host.and_then(|host| host.token.as_ref()?.authority.clone());
        Some(Gateway { node, host, join: Join { server, authority }, key })
    }
}

struct Gateway<'view> {
    node: &'view NodeName,
    host: Option<&'view Host>,
    join: Join,
    key: Option<&'view BootstrapKey>,
}

struct Situation<'view> {
    hosts: &'view BTreeMap<NodeName, Installation>,
    fenced: &'view BTreeSet<NodeName>,
    control_plane: &'view ControlPlane,
    gateway: Gateway<'view>,
}

impl Situation<'_> {
    fn servers(&self) -> impl Iterator<Item = (&NodeName, &Voter, &Host)> { self.control_plane.voters.iter().filter_map(|(node, voter)| Some((node, voter, self.hosts.get(node)?.host()?))) }

    fn admit(&self, token: Token) -> Step {
        let is_configured = |host: &Host| host.configured.as_ref().is_some_and(|configured| configured.hash() == token.hash());
        let coming = self.servers().find(|(_, voter, host)| !voter.is_ready && host.failure.is_none() && host.database.holds(&voter.member.name) && is_configured(host));
        match (coming, self.servers().find(|(_, voter, _)| voter.is_ready)) {
            (Some((node, _, host)), _) => not_ready(node, host),
            (None, Some((node, ..))) => {
                let absence = self.control_plane.led(self.hosts).and_then(|()| self.control_plane.absence(node, Departure::Temporary));
                absence.map_or_else(Step::Wait, |_| run(Action::Open { node: node.clone(), token }))
            }
            (None, None) => unanswered(self.gateway.node),
        }
    }

    fn leads_here(&self, phase: &Phase) -> bool {
        match phase {
            Phase::Joining(Join { server, authority }) =>
                self.control_plane.voters.values().any(|voter| voter.member.address == *server) && (self.gateway.join.authority.is_none() || *authority == self.gateway.join.authority),
            Phase::Founding | Phase::Voting => false,
        }
    }

    fn running(&self, node: &NodeName) -> Result<Option<Version>, Reason> {
        let version = match self.hosts.get(node) {
            Some(Installation::K3s(host)) if host.activity != Activity::Stopped => started(host),
            Some(Installation::None(_) | Installation::K3s(_)) => Ok(None),
            None => self.control_plane.nodes.get(node).map_or(Ok(None), Registration::version),
        };
        version.map_err(|failure| unreadable(node, failure))
    }
}

// --- [STEPS]

#[must_use]
#[derive(Debug, PartialEq, Eq, derive_more::Display)]
pub enum Step {
    #[display("every member is as declared")]
    Settled,
    Run(Command),
    Wait(Reason),
}

#[must_use]
#[derive(Debug, PartialEq, Eq, derive_more::Display)]
pub struct Command(Action);

impl Command {
    pub const fn action(&self) -> &Action { &self.0 }

    pub(crate) fn into_action(self) -> Action { self.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Action {
    #[display("start a new cluster on `{_0}`")]
    Found(NodeName),
    #[display("start K3s on {}{}", listed(nodes), cause.iter().format_with("", |cause, output| output(&format_args!(", as {cause}"))))]
    Start { nodes: BTreeSet<NodeName>, role: Role, cause: Option<Expiration> },
    #[display("join `{node}` to the cluster through `{through}`")]
    Join { node: NodeName, through: NodeName, join: Join },
    #[display("lead `{node}` to the cluster through `{through}`")]
    Redirect { node: NodeName, through: NodeName, join: Join },
    #[display("give the cluster its declared token through `{through}`")]
    Rotate { through: NodeName, login: Token, former: Token },
    #[display("restart K3s on `{node}` with the token of hash {}, which opens its database", token.hash())]
    Open { node: NodeName, token: Token },
    #[display("restart K3s on `{node}` with its declared release and settings")]
    Update { node: NodeName, join: Option<Join> },
    #[display("move the pods of `{_0}` to other nodes")]
    Drain(NodeName),
    #[display("let `{_0}` take pods again")]
    Readmit(NodeName),
    #[display("remove `{node}` from etcd")]
    Expel { node: NodeName, member: EtcdMember },
    #[display("remove K3s from `{_0}`")]
    Remove(NodeName),
    #[display("give up the pods and volumes of `{_0}`, whose host has stopped")]
    TakeOutOfService(NodeName),
    #[display("delete the node `{node}` from the cluster")]
    Forget { node: NodeName, uid: String },
}

impl Action {
    pub const fn new_member(&self) -> Option<&NodeName> { if let Self::Found(node) | Self::Join { node, .. } = self { Some(node) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Reason {
    #[display("nothing answers on {}", listed(_0))]
    Unanswered(BTreeSet<NodeName>),
    #[display("no server is left that holds the state of the cluster. Go back to a snapshot")]
    Stateless,
    #[display("the control plane has no quorum{}", causes(away, failure.as_ref()))]
    NoQuorum {
        away: BTreeSet<NodeName>,
        failure: Option<String>,
    },
    #[display("{} serves another cluster than the one that answers", listed(_0))]
    OtherCluster(BTreeSet<NodeName>),
    #[display("K3s is not ready on {}", failures(_0))]
    NotReady(BTreeMap<NodeName, Option<String>>),
    #[display("no server leads {} since the last start of a server, so services still send visitors to pods that end", _0.iter().map(|controller| format!("`{controller}`")).format(", "))]
    Leaderless(BTreeSet<String>),
    #[display("{} copies the database before it votes", _0.as_ref().map_or_else(|| "a server that joins".to_owned(), |node| format!("`{node}`")))]
    Joining(Option<NodeName>),
    #[display("`{node}` has to stay while {} cannot vote, as the control plane then needs {} of its {} servers", listed(away), quorum.needed(), quorum.voters)]
    Margin {
        node: NodeName,
        away: BTreeSet<NodeName>,
        quorum: Quorum,
    },
    #[display("`{node}` still holds {}", occupants.iter().map(ToString::to_string).chain(volumes.iter().map(|volume| format!("volume `{volume}`"))).format(", "))]
    Occupied {
        node: NodeName,
        occupants: Vec<Occupant>,
        volumes: BTreeSet<String>,
    },
    #[display("the host of `{_0}` was to have stopped, and the cluster still hears from it")]
    Reporting(NodeName),
    #[display("`{_0}` has to stay, as the control plane has no other server. Let one join and take this one out of the declaration")]
    Needed(NodeName),
    #[display("the former host of `{_0}` may still run its pods. Prove that it stopped")]
    Unfenced(NodeName),
    #[display("a database opens with the token of hash {_0} alone, which no host has any more. Declare that token first")]
    UnknownToken(TokenHash),
    Release(UnsupportedStep),
    #[display("`{node}` runs K3s `{version}`, and nobody can tell which releases may follow it")]
    Unreadable {
        node: NodeName,
        version: String,
    },
    #[display("{_0}")]
    Withheld(String),
}

impl Error for Reason {}

impl Reason {
    pub const fn is_transient(&self) -> bool {
        match self {
            Self::Unanswered(_)
            | Self::NoQuorum { .. }
            | Self::OtherCluster(_)
            | Self::NotReady(_)
            | Self::Leaderless(_)
            | Self::Joining(_)
            | Self::Margin { .. }
            | Self::Occupied { .. }
            | Self::Reporting(_)
            | Self::Withheld(_) => true,
            Self::Stateless | Self::Needed(_) | Self::Unfenced(_) | Self::UnknownToken(_) | Self::Release(_) | Self::Unreadable { .. } => false,
        }
    }
}

fn listed(nodes: &BTreeSet<NodeName>) -> impl fmt::Display { nodes.iter().format_with(", ", |node, output| output(&format_args!("`{node}`"))) }

fn causes(away: &BTreeSet<NodeName>, failure: Option<&String>) -> impl fmt::Display {
    let absence = away.first().map(|_| format!("{} cannot vote", listed(away)));
    absence.into_iter().chain(failure.cloned()).map(|cause| format!(": {cause}")).join("")
}

fn failures(nodes: &BTreeMap<NodeName, Option<String>>) -> impl fmt::Display {
    nodes.iter().format_with(", ", |(node, failure), output| match failure {
        Some(failure) => output(&format_args!("`{node}` ({failure})")),
        None => output(&format_args!("`{node}`")),
    })
}

// --- [ORDER]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Progress {
    Unsettled,
    Outdated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Turn {
    Repair,
    Enrollment,
    Dismissal,
    Servers(Progress),
    Agents(Progress),
    Removal,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NEXT_STEP]

impl Topology {
    pub fn next(&self, Observation { hosts, silent, control_plane }: &Observation, fenced: &BTreeSet<NodeName>) -> Step {
        let control_plane = match control_plane {
            Ok(control_plane) => control_plane,
            Err(failure) => return self.awaken(hosts, silent, failure.as_ref()),
        };
        let situation = match control_plane.gateway(hosts, &self.cluster.token) {
            _ if !control_plane.others.is_empty() => return Step::Wait(Reason::OtherCluster(control_plane.others.clone())),
            None => return Step::Wait(Reason::NoQuorum { away: control_plane.away(), failure: None }),
            Some(gateway) => Situation { hosts, fenced, control_plane, gateway },
        };
        let nodes = self.members.iter().map(|member| &member.node.name).chain(hosts.keys()).chain(control_plane.voters.keys()).chain(control_plane.nodes.keys());
        let nodes = nodes.cloned().chain(control_plane.joining.iter().filter_map(EtcdMember::node)).collect::<BTreeSet<_>>();
        let unnamed = control_plane.joining.iter().filter(|member| member.node().is_none()).map(|_| (Turn::Repair, Step::Wait(Reason::Joining(None))));
        let rotation = self.rotation(&situation).map(|step| (Turn::Repair, step));
        let turns = rotation.into_iter().chain(nodes.iter().filter_map(|node| self.turn(node, &situation))).chain(unnamed);
        let mut turns = turns.into_grouping_map().min_by_key(|_, step| matches!(step, Step::Wait(_))).into_iter().collect::<BTreeMap<_, _>>();
        let servers = turns.range(..Turn::Agents(Progress::Unsettled)).next();
        let agents = turns.range(Turn::Agents(Progress::Unsettled)..Turn::Removal).next().filter(|(turn, _)| servers.is_none() || **turn == Turn::Agents(Progress::Unsettled));
        let next = [servers, agents, turns.get_key_value(&Turn::Removal)].into_iter().flatten().min_by_key(|(_, step)| matches!(step, Step::Wait(_))).map(|(turn, _)| *turn);
        next.and_then(|turn| turns.remove(&turn)).unwrap_or(Step::Settled)
    }

    fn awaken(&self, hosts: &BTreeMap<NodeName, Installation>, silent: &BTreeSet<NodeName>, failure: Option<&String>) -> Step {
        let servers = || hosts.iter().filter_map(|(node, installation)| Some((node, installation.host()?))).filter(|(_, host)| host.role == Role::Server);
        let is_reset = servers().any(|(_, host)| matches!(host.database, Database::Reset(_)));
        let holders = servers().filter(|(_, host)| match &host.database {
            Database::Reset(_) => true,
            Database::Initialized(store) => store.member.is_some() && !is_reset,
            Database::None | Database::Tombstone => false,
        });
        let holders = holders.collect::<BTreeMap<_, _>>();
        let members = holders.values().filter_map(|host| host.database.store()).flat_map(|store| &store.members);
        let away = members.filter(|node| !holders.contains_key(*node)).cloned().collect::<BTreeSet<_>>();
        let unanswered = || self.servers().filter(|node| !hosts.contains_key(*node)).chain(silent).cloned().collect::<BTreeSet<_>>();
        let nodes = |is_included: fn(&Host) -> bool| holders.iter().filter(|(_, host)| is_included(host)).map(|(node, _)| (*node).clone()).collect::<BTreeSet<_>>();
        let (stopped, expired) = (nodes(|host| host.activity == Activity::Stopped), nodes(Host::has_expired));
        let cause = holders.values().filter_map(|host| host.expiration).min();
        let sealed = holders.iter().filter_map(|(node, host)| Some((*node, host.sealed()?)));
        let (openable, unopened): (Vec<_>, Vec<_>) = sealed.partition_map(|(node, key)| match self.known(hosts, key) {
            Some(token) => Either::Left(Action::Open { node: node.clone(), token }),
            None => Either::Right(key.clone()),
        });
        let (open, unknown) = (openable.into_iter().next(), unopened.into_iter().next());
        let has_quorum = is_reset || holders.len() >= Quorum { voters: holders.len() + away.len() }.needed();
        let correctable = holders.iter().find(|(node, host)| self.is_correctable(node, host)).map(|(node, _)| (*node).clone());
        match (open, correctable, unknown) {
            (Some(open), ..) => run(open),
            _ if !stopped.is_empty() => run(Action::Start { nodes: stopped, role: Role::Server, cause: None }),
            _ if !expired.is_empty() => run(Action::Start { nodes: expired, role: Role::Server, cause }),
            (None, Some(node), _) => run(Action::Update { node, join: None }),
            (None, None, Some(key)) => Step::Wait(Reason::UnknownToken(key)),
            (None, None, None) if !holders.is_empty() && has_quorum => Step::Wait(Reason::NotReady(holders.into_iter().map(|(node, host)| (node.clone(), host.failure.clone())).collect())),
            (None, None, None) if !holders.is_empty() => Step::Wait(Reason::NoQuorum { away, failure: failure.cloned() }),
            (None, None, None) if !unanswered().is_empty() => Step::Wait(Reason::Unanswered(unanswered())),
            (None, None, None) => self.found(hosts),
        }
    }

    fn found(&self, hosts: &BTreeMap<NodeName, Installation>) -> Step {
        let Some(first) = &self.founder else { return Step::Wait(Reason::Stateless) };
        let installed = || hosts.iter().filter_map(|(node, installation)| Some((node, installation.host()?)));
        let is_server = |node: &NodeName| self.role(node) == Some(Role::Server);
        match installed().find(|(_, host)| host.phase == Phase::Founding) {
            Some((node, host)) if host.activity != Activity::Stopped && host.failure.is_none() && (!is_server(node) || self.is_current(node, host)) => not_ready(node, host),
            Some((node, _)) if is_server(node) => run(Action::Found(node.clone())),
            Some((node, _)) => run(Action::Remove(node.clone())),
            None if installed().any(|(node, host)| node == first && host.role == Role::Agent) => run(Action::Remove(first.clone())),
            None => run(Action::Found(first.clone())),
        }
    }

    fn is_correctable(&self, node: &NodeName, host: &Host) -> bool {
        let is_supported = matches!(started(host), Ok(Some(version)) if is_same_minor(version, self.release.version) && version <= self.release.version);
        let opens_database = host.database.store().and_then(|store| store.key.as_ref()).is_none_or(|key| key.token == self.cluster.token.hash());
        is_supported && opens_database && host.failure.is_some() && self.role(node) == Some(Role::Server) && !self.is_current(node, host)
    }

    // --- [TOKENS]

    fn known(&self, hosts: &BTreeMap<NodeName, Installation>, key: &TokenHash) -> Option<Token> {
        let tokens = hosts.values().filter_map(Installation::host).flat_map(Host::tokens);
        tokens.chain([&self.cluster.token]).find(|token| token.hash() == *key).cloned()
    }

    fn rotation(&self, situation: &Situation<'_>) -> Option<Step> {
        let BootstrapKey { token: key, .. } = situation.gateway.key.filter(|key| key.token != self.cluster.token.hash())?;
        let through = situation.servers().filter(|(_, voter, _)| voter.is_ready).find_map(|(node, _, host)| {
            let former = host.token.as_ref().filter(|token| token.hash() == *key)?;
            Some(Action::Rotate { through: node.clone(), login: host.started.as_ref()?.token.clone(), former: former.clone() })
        });
        Some(match (through, self.known(situation.hosts, key)) {
            (Some(rotate), _) => run(rotate),
            (None, Some(token)) => situation.admit(token),
            (None, None) => Step::Wait(Reason::UnknownToken(key.clone())),
        })
    }

    fn enter(&self, action: Action, situation: &Situation<'_>) -> Step {
        let Gateway { node, host, .. } = &situation.gateway;
        match (self.rotation(situation), host.filter(|host| host.accepts(&self.cluster.token))) {
            (Some(step), _) => step,
            (None, Some(host)) if host.activity == Activity::Running => run(action),
            (None, Some(host)) => not_ready(node, host),
            (None, None) => situation.admit(self.cluster.token.clone()),
        }
    }

    fn unseal(&self, node: &NodeName, host: &Host, Situation { hosts, control_plane, .. }: &Situation<'_>) -> Option<Step> {
        let BootstrapKey { token: key, .. } = host.database.store()?.key.as_ref().filter(|key| key.token != self.cluster.token.hash())?;
        Some(match (host.sealed(), self.known(hosts, key), control_plane.voters.get(node)) {
            (Some(_), Some(token), _) => run(Action::Open { node: node.clone(), token }),
            (Some(_), None, Some(voter)) if control_plane.absence(node, Departure::Final).is_ok() => expel(node, &voter.member),
            (Some(_), None, _) => Step::Wait(Reason::UnknownToken(key.clone())),
            (None, ..) if host.activity == Activity::Stopped || host.has_expired() => start(node, host),
            (None, ..) => not_ready(node, host),
        })
    }

    // --- [TURNS]

    fn turn(&self, node: &NodeName, situation: &Situation<'_>) -> Option<(Turn, Step)> {
        let Situation { hosts, control_plane, .. } = situation;
        let installation = hosts.get(node);
        let host = installation.and_then(Installation::host);
        match (self.role(node), control_plane.joining(node), control_plane.voters.get(node)) {
            (Some(Role::Server), Some(member), _) => Some((Turn::Repair, match host {
                Some(host) if host.activity == Activity::Stopped && host.database.holds(&member.name) => start(node, host),
                Some(_) | None => Step::Wait(Reason::Joining(Some(node.clone()))),
            })),
            (Some(Role::Agent) | None, Some(member), _) => Some((Turn::Repair, expel(node, member))),
            (Some(Role::Server), None, Some(Voter { member, is_ready: false })) => Some((Turn::Repair, match (installation, host) {
                (None, _) => unanswered(node),
                (Some(_), Some(host)) if host.database.holds(&member.name) => self.settle(node, host, situation)?.1,
                (Some(_), _) => expel(node, member),
            })),
            (Some(Role::Server), None, Some(Voter { is_ready: true, .. })) => match host {
                None => Some((Turn::Servers(Progress::Outdated), unanswered(node))),
                Some(host) if host.activity != Activity::Running => Some((Turn::Repair, self.settle(node, host, situation)?.1)),
                Some(host) if host.phase != Phase::Voting => Some((Turn::Enrollment, self.settle(node, host, situation)?.1)),
                Some(host) => self.settle(node, host, situation).map(|(progress, step)| (Turn::Servers(progress), step)),
            },
            (Some(Role::Server), None, None) => Some((Turn::Enrollment, self.enroll(node, Role::Server, situation)?)),
            (Some(Role::Agent), None, None) => self.serve(node, situation).map(|(progress, step)| (Turn::Agents(progress), step)),
            (Some(Role::Agent) | None, None, Some(voter)) => Some((if voter.is_ready { Turn::Dismissal } else { Turn::Repair }, leave(node, situation)?)),
            (None, None, None) => Some((Turn::Removal, leave(node, situation)?)),
        }
    }

    fn serve(&self, node: &NodeName, situation: &Situation<'_>) -> Option<(Progress, Step)> {
        let Situation { hosts, control_plane, gateway, .. } = situation;
        match (hosts.get(node), control_plane.nodes.get(node)) {
            (None, Some(registration)) if registration.is_ready() && registration.version() == Ok(Some(self.release.version)) => None,
            (None, _) => Some((Progress::Outdated, unanswered(node))),
            (Some(Installation::K3s(host)), Some(_)) if host.role == Role::Agent && situation.leads_here(&host.phase) => self.settle(node, host, situation),
            (Some(Installation::K3s(host)), Some(_)) if host.role == Role::Agent =>
                Some((Progress::Unsettled, self.enter(Action::Redirect { node: node.clone(), through: gateway.node.clone(), join: gateway.join.clone() }, situation))),
            (Some(Installation::None(_) | Installation::K3s(_)), _) => Some((Progress::Unsettled, self.enroll(node, Role::Agent, situation)?)),
        }
    }

    fn enroll(&self, node: &NodeName, role: Role, situation: &Situation<'_>) -> Option<Step> {
        let Situation { hosts, control_plane, gateway, .. } = situation;
        let others = self.servers().filter(|other| role == Role::Server && *other != node);
        let mut others = others.filter_map(|other| Some((other, hosts.get(other)?.host()?)));
        match (hosts.get(node), control_plane.nodes.get(node)) {
            (None, _) => Some(unanswered(node)),
            (Some(Installation::None(_)), Some(_)) => leave(node, situation),
            (Some(Installation::K3s(host)), _) if host.role != role => leave(node, situation),
            (Some(Installation::K3s(host)), _) if self.is_joining(node, host, situation) => Some(not_ready(node, host)),
            (Some(Installation::None(_) | Installation::K3s(_)), _) => Some(match others.find(|(other, host)| self.is_joining(other, host, situation)) {
                Some((other, host)) => not_ready(other, host),
                None => {
                    let join = || self.enter(Action::Join { node: node.clone(), through: gateway.node.clone(), join: gateway.join.clone() }, situation);
                    self.supports(role, None, situation).map_or_else(Step::Wait, |()| join())
                }
            }),
        }
    }

    fn is_joining(&self, node: &NodeName, host: &Host, situation: &Situation<'_>) -> bool {
        let is_starting = matches!(host.activity, Activity::Starting | Activity::Stopping) && host.failure.is_none() && host.database == Database::None;
        let is_let_in = |join: &Join| situation.control_plane.voters.values().any(|voter| voter.is_ready && voter.member.address == join.server);
        is_starting && matches!(&host.phase, Phase::Joining(join) if is_let_in(join)) && situation.leads_here(&host.phase) && self.is_current(node, host)
    }

    fn settle(&self, node: &NodeName, host: &Host, situation: &Situation<'_>) -> Option<(Progress, Step)> {
        let Situation { hosts, control_plane, gateway, .. } = situation;
        let registration = control_plane.nodes.get(node);
        let is_ready = host.activity == Activity::Running && registration.is_some_and(Registration::is_ready) && control_plane.voters.get(node).is_none_or(|voter| voter.is_ready);
        let update = || match host.role {
            Role::Server => run(Action::Update { node: node.clone(), join: None }),
            Role::Agent => self.enter(Action::Update { node: node.clone(), join: Some(gateway.join.clone()) }, situation),
        };
        let may_enter_again = is_ready && host.role == Role::Server && host.phase != Phase::Voting;
        let change = match host.expiration {
            _ if may_enter_again || !self.is_current(node, host) => Some(update()),
            Some(_) if is_ready || host.has_expired() => Some(start(node, host)),
            Some(_) | None => None,
        };
        let replaces_kubelet = matches!(started(host), Ok(Some(version)) if !is_same_minor(version, self.release.version));
        let has_pods = registration.is_some_and(|registration| !registration.is_drained()) && (is_ready || !host.has_expired());
        let must_drain = replaces_kubelet && host.failure.is_none() && has_pods;
        let permitted = |step: Step| {
            let from = started(host).map_err(|failure| unreadable(node, failure));
            let supported = from.and_then(|from| self.supports(host.role, from, situation)).and_then(|()| control_plane.absence(node, Departure::Temporary));
            let (progress, led) = if is_ready { (Progress::Outdated, control_plane.led(hosts)) } else { (Progress::Unsettled, Ok(())) };
            (progress, supported.and(led).map_or_else(Step::Wait, |()| step))
        };
        let unsealed = self.unseal(node, host, situation).map(|step| (Progress::Unsettled, step));
        unsealed.or_else(|| match (change, host.activity) {
            (Some(change), _) if !must_drain => Some(permitted(change)),
            (Some(_), _) if is_ready => Some(permitted(run(Action::Drain(node.clone())))),
            (_, Activity::Stopped) => Some((Progress::Unsettled, start(node, host))),
            _ if !is_ready => Some((Progress::Unsettled, not_ready(node, host))),
            (_, Activity::Starting | Activity::Running | Activity::Stopping) =>
                registration.filter(|registration| registration.is_withdrawn()).map(|_| (Progress::Unsettled, run(Action::Readmit(node.clone())))),
        })
    }

    fn supports(&self, role: Role, from: Option<Version>, situation: &Situation<'_>) -> Result<(), Reason> {
        let Situation { control_plane: ControlPlane { voters, nodes, .. }, gateway, .. } = situation;
        gateway.join.authority.is_some().ok_or_else(|| Reason::Unanswered([gateway.node.clone()].into()))?;
        let members = nodes.keys().chain(voters.keys()).collect::<BTreeSet<_>>();
        let versions = members.into_iter().filter_map(|node| Some(situation.running(node).transpose()?.map(|version| (if voters.contains_key(node) { Role::Server } else { Role::Agent }, version))));
        let versions = versions.collect::<Result<Vec<_>, _>>()?;
        self.release.version.supports(role, from, versions).map_err(Reason::Release)
    }
}

// --- [DEPARTURE]

fn leave(node: &NodeName, Situation { hosts, fenced, control_plane, .. }: &Situation<'_>) -> Option<Step> {
    let (installation, voter) = (hosts.get(node), control_plane.voters.get(node));
    let is_running = match installation.and_then(Installation::host) {
        Some(host) => host.activity == Activity::Running,
        None => voter.is_some_and(|voter| voter.is_ready),
    };
    match (voter, installation, control_plane.nodes.get(node)) {
        (_, _, Some(registration)) if is_running && registration.is_ready() && !registration.is_drained() =>
            Some(control_plane.led(hosts).map_or_else(Step::Wait, |()| run(Action::Drain(node.clone())))),
        (Some(Voter { member, .. }), ..) => Some(control_plane.absence(node, Departure::Final).map_or_else(Step::Wait, |_| expel(node, member))),
        (None, Some(Installation::K3s(_)), _) => Some(run(Action::Remove(node.clone()))),
        (None, Some(Installation::None(_)) | None, None) => None,
        (None, Some(Installation::None(system)), Some(registration)) => Some(forget(node, registration, system.is_host_of(&registration.node.system), fenced.contains(node))),
        (None, None, Some(registration)) => Some(forget(node, registration, false, fenced.contains(node))),
    }
}

fn forget(name: &NodeName, registration: &Registration, has_ended: bool, is_fenced: bool) -> Step {
    let Registration { node, occupants, volumes, .. } = registration;
    let had_host = !node.system.machine_id.is_empty();
    match (has_ended || !had_host, is_fenced) {
        (false, false) => Step::Wait(Reason::Unfenced(name.clone())),
        (false, true) if registration.is_ready() => Step::Wait(Reason::Reporting(name.clone())),
        _ if registration.is_vacant() && volumes.is_empty() => run(Action::Forget { node: name.clone(), uid: node.uid.clone() }),
        _ if !node.is_out_of_service => run(Action::TakeOutOfService(name.clone())),
        _ => Step::Wait(Reason::Occupied { node: name.clone(), occupants: occupants.clone().unwrap_or_default(), volumes: volumes.clone() }),
    }
}

// --- [VERSIONS]

fn started(host: &Host) -> Result<Option<Version>, InvalidVersion> { host.started.as_ref().map(|started| started.release.clone()).transpose() }

const fn is_same_minor(version: Version, other: Version) -> bool { version.major == other.major && version.minor == other.minor }

fn unreadable(node: &NodeName, InvalidVersion(version): InvalidVersion) -> Reason { Reason::Unreadable { node: node.clone(), version } }

// --- [CONSTRUCTION]

const fn run(action: Action) -> Step { Step::Run(Command(action)) }

fn start(node: &NodeName, host: &Host) -> Step { run(Action::Start { nodes: [node.clone()].into(), role: host.role, cause: host.expiration }) }

fn expel(node: &NodeName, member: &EtcdMember) -> Step { run(Action::Expel { node: node.clone(), member: member.clone() }) }

fn unanswered(node: &NodeName) -> Step { Step::Wait(Reason::Unanswered([node.clone()].into())) }

fn not_ready(node: &NodeName, host: &Host) -> Step { Step::Wait(Reason::NotReady([(node.clone(), host.failure.clone())].into())) }
