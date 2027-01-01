use core::error::Error;
use core::hash::Hash;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_firewall::HostPolicy;
use zirbana_kubernetes::nodes::Occupant;

use crate::configuration::{Cluster, Join, Node, NodeName, ReservedOption, Role, Token, TokenHash};
use crate::members::{Expiration, Host, Member};
use crate::observation::{EtcdMember, Installation, Observation, Registration, Seat, Status};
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
        let members = nodes.map(|(role, node)| Ok((node.name.clone(), Member { role, configuration: cluster.configuration(&node)?, node }))).collect::<Result<Vec<_>, ReservedOption>>()?;
        let repeated = members.iter().map(|(name, _)| name).duplicates().next().cloned();
        repeated.map_or(Ok(()), |name| Err(InvalidTopology::Repeated(name)))?;
        Ok(Self { cluster, release, members: members.into_iter().collect() })
    }

    pub fn revision(&self, node: &NodeName) -> Option<&str> { self.members.get(node).map(|member| member.configuration.revision.as_str()) }

    pub fn policy(&self, node: &NodeName) -> HostPolicy {
        let others = self.members.iter().filter(|(name, _)| *name != node).map(|(_, member)| (member.role, &member.node));
        let admissions = self.role(node).map_or_default(|role| self.cluster.admissions(role, others));
        HostPolicy { admissions, forwarded: self.cluster.forwarded(), ..HostPolicy::default() }
    }

    pub fn without(mut self, node: &NodeName) -> Option<Self> {
        self.members.remove(node);
        let has_server = self.servers().next().is_some();
        has_server.then_some(self)
    }

    pub(crate) fn role(&self, node: &NodeName) -> Option<Role> { self.members.get(node).map(|member| member.role) }
    pub(crate) fn servers(&self) -> impl Iterator<Item = &NodeName> { self.members.iter().filter(|(_, member)| member.role == Role::Server).map(|(name, _)| name) }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Departure {
    Temporary,
    Final,
}

// --- [ACTIONS]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Action {
    #[display("start a new cluster on `{_0}`")]
    Found(NodeName),
    #[display("read snapshot `{}` on `{first}`, and end K3s with its pods on every host", recovery.snapshot.name)]
    Halt { first: NodeName, recovery: Recovery },
    #[display("restore snapshot `{}` on `{first}`, and delete the databases of the others", recovery.snapshot.name)]
    Restore { first: NodeName, recovery: Recovery, token: Token },
    #[display("start the restored cluster on `{first}`")]
    Resume { first: NodeName, recovery: Option<Recovery> },
    #[display("start K3s on `{node}`{}{}", expiration.map_or_default(|expiration| format!(" ({expiration})")), token.as_ref().map_or_default(|token| format!(" with the token {}", token.hash)))]
    Start { node: NodeName, expiration: Option<Expiration>, token: Option<Token> },
    #[display("join `{node}` to the cluster through {}", join.server)]
    Join { node: NodeName, join: Join },
    #[display("give the cluster its declared token through `{through}`")]
    Rotate { through: NodeName, login: Token, former: Token },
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
    pub const fn new_member(&self) -> Option<&NodeName> { if let Self::Found(node) | Self::Resume { first: node, .. } | Self::Join { node, .. } = self { Some(node) } else { None } }

    pub const fn recovery(&self) -> Option<&Recovery> {
        match self {
            Self::Restore { recovery, .. } => Some(recovery),
            Self::Resume { recovery, .. } => recovery.as_ref(),
            _ => None,
        }
    }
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
    #[display("`{node}` runs K3s `{version}`, and nobody can tell which releases may follow it")]
    Unreadable {
        node: NodeName,
        version: String,
    },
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
            Self::Stateless | Self::Needed(_) | Self::Unfenced(_) | Self::UnknownToken(_) | Self::Release(_) | Self::Unreadable { .. } => false,
        }
    }
}

impl Error for Reason {}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Observation {
    pub fn absence(&self, node: &NodeName) -> Result<Absence, Reason> {
        match (&self.control_plane, self.nodes.get(node).and_then(Status::host)) {
            (Ok(_), _) => self.permit(node, Departure::Temporary),
            (Err(_), Some(Host { role: Role::Agent, .. })) => Ok(Absence::Unnoticed),
            (Err(failure), _) => {
                let silent = self.nodes.iter().filter(|(_, status)| matches!(status.installation, Installation::Unknown));
                Err(Reason::NoQuorum { away: silent.map(|(name, _)| name.clone()).collect(), failure: failure.clone() })
            }
        }
    }

    pub(crate) fn permit(&self, node: &NodeName, departure: Departure) -> Result<Absence, Reason> {
        let Status { seat, registration, .. } = self.nodes.get(node).unwrap_or(const { &Status { .. } });
        let others = self.nodes.iter().filter(|(name, status)| *name != node && matches!(status.seat, Some(Seat::Voter { .. }))).count();
        let away = self.away().into_iter().filter(|name| name != node).collect::<BTreeSet<_>>();
        let learner = self.nodes.iter().find(|(_, status)| matches!(status.seat, Some(Seat::Learner(_)))).map(|(name, _)| name);
        let leaderless = self.leaderless();
        let quorum = match departure {
            Departure::Temporary => Quorum { voters: others + 1 },
            Departure::Final => Quorum { voters: others },
        };
        match (seat, learner, departure) {
            _ if registration.as_ref().is_some_and(Registration::is_ready) && !leaderless.is_empty() => Err(Reason::Leaderless(leaderless)),
            (None | Some(Seat::OtherCluster), ..) => Ok(Absence::Unnoticed),
            (Some(Seat::Learner(_) | Seat::Voter { is_ready: true, .. }), Some(learner), _) => Err(Reason::Joining(learner.clone())),
            _ if others.saturating_sub(away.len()) >= quorum.needed() => Ok(Absence::Unnoticed),
            _ if !away.is_empty() => Err(Reason::Margin { node: node.clone(), away, quorum }),
            (.., Departure::Temporary) => Ok(Absence::Interrupting),
            (.., Departure::Final) => Err(Reason::Needed(node.clone())),
        }
    }

    pub(crate) fn away(&self) -> BTreeSet<NodeName> { self.nodes.iter().filter(|(_, status)| matches!(status.seat, Some(Seat::Voter { is_ready: false, .. }))).map(|(name, _)| name.clone()).collect() }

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
