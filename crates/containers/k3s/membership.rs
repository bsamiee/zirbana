use core::error::Error;
use core::hash::Hash;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::{Itertools, iproduct};
use nonempty_collections::NEVec;
use zirbana_firewall::{Forwarding, HostPolicy, IngressRule, Ports, Protocol};
use zirbana_kubernetes::nodes::Occupant;

use crate::configuration::{Cluster, Member, Node, NodeName, PORT, Phase, ReservedOption, Role, Token, TokenHash};
use crate::members::{Expiration, Host};
use crate::observation::{EtcdMember, Observation, Registration, Seat, Status};
use crate::release::{Release, UnsupportedStep, Version};
use crate::snapshots::Recovery;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATION]

#[derive(Debug, Clone)]
pub struct Topology {
    pub mut(self) cluster: Cluster,
    pub mut(self) release: Release,
    pub(crate) members: BTreeMap<NodeName, Member>,
}

impl Topology {
    pub fn new(cluster: Cluster, release: Release, servers: NEVec<Node>, agents: Vec<Node>) -> Result<Self, InvalidTopology> {
        (release.version >= Version::OLDEST).ok_or(InvalidTopology::TooOld(release.version))?;
        let nodes = iter::chain(servers.into_iter().map(|node| (Role::Server, node)), agents.into_iter().map(|node| (Role::Agent, node)));
        let members = nodes.map(|(role, node)| Ok((node.name.clone(), cluster.member(role, node)?))).collect::<Result<Vec<_>, ReservedOption>>()?;
        let repeated = members.iter().map(|(name, _)| name).duplicates().next().cloned();
        repeated.map_or(Ok(()), |name| Err(InvalidTopology::Repeated(name)))?;
        Ok(Self { cluster, release, members: members.into_iter().collect() })
    }

    pub fn revision(&self, node: &NodeName) -> Option<&str> { self.members.get(node).map(|member| member.revision.as_str()) }

    pub fn policy(&self, node: &NodeName) -> HostPolicy {
        const KUBELET: u16 = 10_250;
        const ETCD: Ports = Ports::new(2379, 2380).unwrap();
        let Cluster { pods, services, traffic, .. } = &self.cluster;
        let others = self.members.iter().filter(|(name, _)| *name != node).flat_map(|(_, member)| member.node.addresses.iter().map(move |&address| (member.role, address)));
        let admissions = self.role(node).map_or_default(|role| {
            let reached = [Some(Protocol::Tcp(KUBELET.into())), (role == Role::Server).then_some(Protocol::Tcp(PORT.into()))];
            let between = others.flat_map(|(other, address)| {
                let etcd = ([role, other] == [Role::Server; 2]).then_some(Protocol::Tcp(ETCD));
                let own = [etcd, Some(Protocol::Udp(traffic.port(address).into()))];
                reached.into_iter().chain(own).map(move |protocol| (protocol, IpNet::from(address)))
            });
            between.chain(iproduct!(reached, pods.iter().copied())).filter_map(|(protocol, source)| Some(IngressRule { protocol: protocol?, source })).collect()
        });
        let forwarded = iproduct!(pods, services).filter(|(pods, services)| pods.addr().is_ipv4() == services.addr().is_ipv4());
        HostPolicy { admissions, forwarded: forwarded.map(|(&source, &destination)| Forwarding { source, destination }).collect(), ..HostPolicy::default() }
    }

    pub fn without(mut self, node: &NodeName) -> Option<Self> {
        self.members.remove(node);
        self.members.values().any(|member| member.role == Role::Server).then_some(self)
    }

    pub(crate) fn role(&self, node: &NodeName) -> Option<Role> { self.members.get(node).map(|member| member.role) }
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

    pub fn fatal<Domain: Hash + Ord, Server: Ord>(self, servers: impl IntoIterator<Item = (Domain, Server)>) -> BTreeMap<Domain, BTreeSet<Server>> {
        let domains = servers.into_iter().into_grouping_map().collect::<BTreeSet<_>>();
        domains.into_iter().filter(|(_, servers)| self.voters.saturating_sub(servers.len()) < self.needed()).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Absence {
    Unnoticed,
    Interrupting,
}

// --- [ACTIONS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Action {
    #[display("read snapshot `{}` on `{first}`, and end K3s with its pods on every host", recovery.snapshot.name)]
    Halt { first: NodeName, recovery: Recovery },
    #[display("restore snapshot `{snapshot}` on `{first}`, and delete the databases of the others")]
    Restore { first: NodeName, snapshot: String, token: Token },
    #[display("bring K3s on `{node}` to its declared release and settings{phase}")]
    Install { node: NodeName, phase: Phase },
    #[display("start K3s on `{node}`{}{}", expiration.map_or_default(|expiration| format!(" ({expiration})")), token.as_ref().map_or_default(|token| format!(" with the token {}", token.hash)))]
    Start { node: NodeName, expiration: Option<Expiration>, token: Option<Token> },
    #[display("give the cluster its declared token through `{through}`")]
    Rotate { through: NodeName, login: Token, former: Token },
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
    pub const fn starts(&self) -> Option<&NodeName> { if let Self::Install { node, .. } | Self::Start { node, .. } = self { Some(node) } else { None } }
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
    #[display("K3s is not ready on {}", _0.iter().map(|(node, failure)| format!("`{node}`{}", failure.as_ref().map_or_default(|failure| format!(" ({failure})")))).format(", "))]
    NotReady(BTreeMap<NodeName, Option<String>>),
    #[display("no server leads {} since the last start of a server, so services still send visitors to pods that end", _0.iter().map(|controller| format!("`{controller}`")).format(", "))]
    Leaderless(BTreeSet<String>),
    #[display("`{_0}` copies the database before it votes")]
    Joining(NodeName),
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
    #[display("a database opens with the token of hash {_0} alone, which no host has and which is not among the given ones. Add it to them")]
    UnknownToken(TokenHash),
    Release(UnsupportedStep),
    #[display("something it uses does not admit `{_0}` yet")]
    Unadmitted(NodeName),
}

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
            | Self::Unadmitted(_) => true,
            Self::Stateless | Self::Needed(_) | Self::Unfenced(_) | Self::UnknownToken(_) | Self::Release(_) => false,
        }
    }
}

impl Error for Reason {}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Observation {
    pub fn absence(&self, node: &NodeName) -> Result<Absence, Reason> {
        match (&self.control_plane, self.nodes.get(node).and_then(Status::host)) {
            (Ok(_), _) => self.permit(node, self.quorum()),
            (Err(_), Some(Host { role: Role::Agent, .. })) => Ok(Absence::Unnoticed),
            (Err(failure), _) => Err(Reason::NoQuorum { away: self.named(|_, status| status.is_unread()), failure: failure.clone() }),
        }
    }

    pub(crate) fn quorum(&self) -> Quorum { Quorum { voters: self.nodes.values().filter(|status| status.voter().is_some()).count() } }

    pub(crate) fn permit(&self, node: &NodeName, quorum: Quorum) -> Result<Absence, Reason> {
        let Status { seat, registration, .. } = self.nodes.get(node).unwrap_or(const { &Status { .. } });
        let present = self.nodes.iter().filter(|(name, status)| *name != node && status.votes()).count();
        let away = self.named(|name, status| name != node && status.voter().is_some() && !status.votes());
        let learner = self.nodes.iter().find(|(_, status)| matches!(status.seat, Some(Seat::Learner(_)))).map(|(name, _)| name);
        let leaderless = self.leaderless();
        match (seat, learner) {
            _ if registration.as_ref().is_some_and(Registration::is_ready) && !leaderless.is_empty() => Err(Reason::Leaderless(leaderless)),
            (None | Some(Seat::OtherCluster), _) => Ok(Absence::Unnoticed),
            (Some(Seat::Learner(_) | Seat::Voter { is_ready: true, .. }), Some(learner)) => Err(Reason::Joining(learner.clone())),
            _ if present >= quorum.needed() => Ok(Absence::Unnoticed),
            _ if !away.is_empty() => Err(Reason::Margin { node: node.clone(), away, quorum }),
            _ if quorum.voters == 0 => Err(Reason::Needed(node.clone())),
            _ => Ok(Absence::Interrupting),
        }
    }

    fn leaderless(&self) -> BTreeSet<String> {
        let servers = self.nodes.values().filter_map(Status::host).filter(|host| host.role == Role::Server);
        let started = servers.filter_map(|host| Some(host.started.as_ref()?.at.as_second())).max();
        self.control_plane.iter().flatten().filter(|(_, renewed)| Some(renewed.as_second()) <= started).map(|(controller, _)| controller.clone()).collect()
    }
}

fn listed(nodes: &BTreeSet<NodeName>) -> impl fmt::Display { nodes.iter().format_with(", ", |node, output| output(&format_args!("`{node}`"))) }

fn causes(away: &BTreeSet<NodeName>, failure: Option<&String>) -> impl fmt::Display {
    let absence = away.first().map(|_| format!("{} cannot vote", listed(away)));
    absence.into_iter().chain(failure.cloned()).map(|cause| format!(": {cause}")).join("")
}
