use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::{join, join3};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::{Identity, MutationBatch, Owner, ProviderError, Refusal, Scope};

use super::{Client, PeerDetails, Reference, Target};
use crate::access::{Connection, Policies, Protocol, Rules};
use crate::control_plane::openings::{Opening, exceed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Policy {
    id: String,
    name: String,
    description: Option<String>,
    enabled: bool,
    rules: Vec<Rule>,
}

impl Policy {
    fn owner(&self) -> Option<Uuid> { Owner::inscribed(self.description.as_deref()?)?.request() }

    fn names(&self, peer: &str) -> bool { self.rules.iter().flat_map(|rule| [&rule.source, &rule.destination]).flatten().any(|target| target.is_peer(peer)) }

    fn grants(&self, connection: &Connection) -> bool { self.enabled && self.rules == [Rule::from(connection)] }

    fn exceeds(&self, connections: &BTreeSet<Connection>, groups: &BTreeMap<&str, BTreeSet<&str>>) -> bool {
        self.enabled && self.rules.iter().any(|rule| exceed(&rule.openings(), connections, |from, to| rule.admits(from, to, groups)))
    }
}

#[serde_as]
#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct Rule {
    name: String,
    enabled: bool,
    action: Action,
    bidirectional: bool,
    protocol: RuleProtocol,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ports: Vec<String>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    port_ranges: Vec<PortRange>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sources: Vec<Reference>,
    #[serde(rename = "sourceResource", default, skip_serializing_if = "Option::is_none")]
    source: Option<Target>,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    destinations: Vec<Reference>,
    #[serde(rename = "destinationResource", default, skip_serializing_if = "Option::is_none")]
    destination: Option<Target>,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct PortRange {
    start: u16,
    end: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Accept,
    Drop,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum RuleProtocol {
    All,
    Tcp,
    Udp,
    Icmp,
    #[serde(rename = "netbird-ssh")]
    Ssh,
    #[serde(other)]
    Other,
}

impl From<&Connection> for Rule {
    fn from(connection: &Connection) -> Self {
        let Connection { from, to, protocol, ports } = connection;
        let (start, end) = (*ports.start(), *ports.end());
        let (ports, port_ranges) = if start == end { (vec![start.to_string()], Vec::new()) } else { (Vec::new(), vec![PortRange { start, end }]) };
        Self {
            name: connection.to_string(),
            enabled: true,
            action: Action::Accept,
            bidirectional: false,
            protocol: match protocol {
                Protocol::Tcp => RuleProtocol::Tcp,
                Protocol::Udp => RuleProtocol::Udp,
            },
            ports,
            port_ranges,
            sources: Vec::new(),
            source: Some(Target::peer(&from.id)),
            destinations: Vec::new(),
            destination: Some(Target::peer(&to.id)),
        }
    }
}

impl Rule {
    fn admits(&self, from: &Identity, to: &Identity, groups: &BTreeMap<&str, BTreeSet<&str>>) -> bool {
        let selects = |selected: &[Reference], target: Option<&Target>, member: &Identity| {
            let is_grouped = || groups.get(member.id.as_str()).is_some_and(|groups| selected.iter().any(|group| groups.contains(group.id.as_str())));
            target.is_some_and(|target| target.is_peer(&member.id)) || is_grouped()
        };
        let leads = |from, to| selects(&self.sources, self.source.as_ref(), from) && selects(&self.destinations, self.destination.as_ref(), to);
        self.enabled && self.action == Action::Accept && (leads(from, to) || (self.bidirectional && leads(to, from)))
    }

    fn openings(&self) -> Vec<Opening> {
        let protocol = match self.protocol {
            RuleProtocol::Icmp => return Vec::new(),
            RuleProtocol::Ssh => return vec![Opening { protocol: Some(Protocol::Tcp), ports: 22..=22 }],
            RuleProtocol::Tcp => Some(Protocol::Tcp),
            RuleProtocol::Udp => Some(Protocol::Udp),
            RuleProtocol::All | RuleProtocol::Other => None,
        };
        let single = self.ports.iter().filter_map(|port| port.parse().ok()).map(|port: u16| port..=port);
        let ranges = self.port_ranges.iter().map(|&PortRange { start, end }| start..=end);
        let every = (self.ports.is_empty() && self.port_ranges.is_empty()).then_some(0..=u16::MAX);
        single.chain(ranges).chain(every).map(|ports| Opening { protocol, ports }).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

#[async_trait]
impl Policies for Client {
    async fn compare(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError> { self.rules(owner, connections).await.map(|(_, rules)| rules) }

    async fn reconcile(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError> {
        let (outdated, rules) = self.rules(owner, connections).await?;
        let additions = rules.missing.iter().map(async |connection| {
            let policy = json!({ "name": connection.to_string(), "description": Owner::inscribe(None, owner), "enabled": true, "rules": [Rule::from(connection)] });
            let created = self.api.write::<Policy>(Method::POST, ["policies"], &policy).await?;
            let confirmed = created.grants(connection).then_some(None);
            confirmed.ok_or_else(|| self.provider().refuse(connection, "NetBird recorded another rule than the one it was sent").unconfirmed())
        });
        let additions = additions.collect::<Vec<_>>();
        let removals = outdated.iter().map(async |id| self.api.delete(["policies", id]).await.map(|()| None)).collect::<Vec<_>>();
        MutationBatch::default().then_each(additions).await?.then_each(removals).await?;
        Ok(Rules { missing: BTreeSet::new(), obsolete: BTreeSet::new(), ..rules })
    }
}

impl Client {
    async fn rules(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<(Vec<String>, Rules), ProviderError> {
        let (peers, policies) = join(self.api.get::<Vec<PeerDetails>>(["peers"], &[]), self.api.get::<Vec<Policy>>(["policies"], &[])).await;
        let (peers, policies) = (peers?, policies?);
        let groups = peers.iter().map(|peer| (peer.id.as_str(), peer.groups.iter().flatten().map(|group| group.id.as_str()).collect::<BTreeSet<_>>())).collect::<BTreeMap<_, _>>();
        let absent = connections.iter().flat_map(|Connection { from, to, .. }| [from, to]).find(|member| !groups.contains_key(member.id.as_str()));
        absent.map_or(Ok(()), |member| Err(self.provider().refuse(&member.id, Refusal::Absent)))?;
        let (own, others) = policies.iter().partition::<Vec<_>, _>(|policy| policy.owner() == Some(owner));
        let granted = connections.iter().filter_map(|connection| Some((connection, own.iter().find(|policy| policy.grants(connection))?.id.as_str()))).collect::<BTreeMap<_, _>>();
        let current = granted.values().copied().collect::<BTreeSet<_>>();
        let outdated = own.iter().filter(|policy| !current.contains(policy.id.as_str()));
        let wider = others.iter().filter(|policy| policy.owner().is_none() && policy.exceeds(connections, &groups));
        let rules = Rules {
            missing: connections.iter().filter(|connection| !granted.contains_key(connection)).cloned().collect(),
            obsolete: outdated.clone().map(|policy| policy.name.clone()).collect(),
            wider: wider.map(|policy| policy.name.clone()).collect(),
            external: None,
        };
        Ok((outdated.map(|policy| policy.id.clone()).collect(), rules))
    }

    pub(super) async fn require_unlinked(&self, peer: &str) -> Result<(), ProviderError> {
        #[derive(Deserialize)]
        struct ExitNode {
            name: String,
            peers: Vec<ExitNodePeer>,
        }
        #[derive(Deserialize)]
        struct ExitNodePeer {
            peer_id: String,
        }
        #[derive(Deserialize)]
        struct Service {
            name: String,
            targets: Vec<ServiceTarget>,
        }
        #[derive(Deserialize)]
        struct ServiceTarget {
            target_id: String,
        }
        let (policies, exit_nodes, services) =
            join3(self.api.get::<Vec<Policy>>(["policies"], &[]), self.api.find::<Vec<ExitNode>>(["exit-nodes"]), self.api.find::<Vec<Service>>(["reverse-proxies", "services"])).await;
        let policies = policies?.into_iter().filter(|policy| policy.owner().is_none() && policy.names(peer)).map(|policy| format!("the policy {}", policy.name));
        let exit_nodes = exit_nodes?.into_iter().flatten().filter(|node| node.peers.iter().any(|member| member.peer_id == peer)).map(|node| format!("the exit node {}", node.name));
        let services = services?.into_iter().flatten().filter(|service| service.targets.iter().any(|target| target.target_id == peer)).map(|service| format!("the service {}", service.name));
        match iter::chain(iter::chain(policies, exit_nodes), services).collect::<Vec<_>>().as_slice() {
            [] => Ok(()),
            links => Err(self.provider().refuse(format_args!("the peer {peer}, which {} name", links.iter().format(", ")), "take the peer out of them first, as NetBird would delete or refuse them")),
        }
    }
}
