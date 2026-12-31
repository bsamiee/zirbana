use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::{join, join3};
use itertools::Itertools;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use serde_with::DefaultOnNull;
use uuid::Uuid;
use zirbana_accounts::{Identity, Mutations, Owner, ProviderError};

use super::{Client, PROVIDER, PeerDetails, Reference, Target};
use crate::access::{Caller, Connection, Protocol, Rules};
use crate::control_plane::{Opening, exceed, listed, members};
use crate::mesh::Policies;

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

    fn grants(&self, connection: &Connection) -> bool { self.enabled && self.rules == [Rule::from(connection)] }
}

#[serde_with::apply(
    Option => #[serde(default, skip_serializing_if = "Option::is_none")],
    Vec => #[serde_as(as = "DefaultOnNull")] #[serde(default, skip_serializing_if = "Vec::is_empty")],
)]
#[serde_with::serde_as]
#[derive(PartialEq, Eq, Deserialize, Serialize)]
struct Rule {
    name: String,
    enabled: bool,
    action: Action,
    bidirectional: bool,
    protocol: RuleProtocol,
    ports: Vec<String>,
    port_ranges: Vec<PortRange>,
    sources: Vec<Reference>,
    #[serde(rename = "sourceResource")]
    source: Option<Target>,
    destinations: Vec<Reference>,
    #[serde(rename = "destinationResource")]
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
    Tcp,
    Udp,
    Icmp,
    #[serde(rename = "netbird-ssh")]
    Ssh,
    #[serde(other)]
    Any,
}

impl From<&Connection> for Rule {
    fn from(connection: &Connection) -> Self {
        let Connection { from, to, protocol, first_port: start, last_port: end } = connection;
        let (ports, port_ranges) = if start == end { (vec![start.to_string()], Vec::new()) } else { (Vec::new(), vec![PortRange { start: *start, end: *end }]) };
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
    fn exceeds(&self, connections: &BTreeSet<Connection>, members: &BTreeMap<&Identity, &PeerDetails>) -> bool {
        let selected = |groups: &[Reference], target: &Option<Target>| {
            let is_grouped = |peer: &PeerDetails| peer.groups.iter().flatten().any(|group| groups.iter().any(|selected| selected.id == group.id));
            let selected = members.iter().filter(|(member, peer)| *target == Some(Target::peer(&member.id)) || is_grouped(peer));
            selected.map(|(member, _)| *member).collect::<Vec<_>>()
        };
        let (sources, targets, openings) = (selected(&self.sources, &self.source), selected(&self.destinations, &self.destination), self.openings());
        let leads = |from: &[&Identity], to: &[&Identity]| exceed(connections, from, to, &openings);
        self.enabled && self.action == Action::Accept && (leads(&sources, &targets) || self.bidirectional && leads(&targets, &sources))
    }

    fn openings(&self) -> Vec<Opening> {
        let protocol = match self.protocol {
            RuleProtocol::Icmp => return Vec::new(),
            RuleProtocol::Ssh => return vec![Opening { protocol: Some(Protocol::Tcp), ports: 22..=22 }],
            RuleProtocol::Tcp => Some(Protocol::Tcp),
            RuleProtocol::Udp => Some(Protocol::Udp),
            RuleProtocol::Any => None,
        };
        let single = self.ports.iter().filter_map(|port| port.parse().ok()).map(|port: u16| port..=port);
        let ranges = self.port_ranges.iter().map(|&PortRange { start, end }| start..=end);
        let every = (self.ports.is_empty() && self.port_ranges.is_empty()).then_some(0..=u16::MAX);
        single.chain(ranges).chain(every).map(|ports| Opening { protocol, ports }).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Policies for Client {
    async fn rules(&self, owner: Uuid, connections: &BTreeSet<Connection<Caller>>, is_applied: bool) -> Result<Rules, ProviderError> {
        let (peers, policies) = join(self.api.get::<Vec<PeerDetails>>(["peers"], &[]), self.api.get::<Vec<Policy>>(["policies"], &[])).await;
        let (peers, policies) = (peers?, policies?);
        let (connections, unlisted) = listed(connections, &peers, |peer| &peer.id, |peer, address| peer.ip == address || peer.ipv6 == Some(address));
        let members = members(&connections, |member| peers.iter().find(|peer| peer.id == member.id));
        let (own, others) = policies.iter().partition::<Vec<_>, _>(|policy| policy.owner() == Some(owner));
        let granted = connections.iter().filter_map(|connection| Some((connection, own.iter().find(|policy| policy.grants(connection))?.id.as_str()))).collect::<BTreeMap<_, _>>();
        let current = granted.values().copied().collect::<BTreeSet<_>>();
        let outdated = own.iter().filter(|policy| !current.contains(policy.id.as_str()));
        let wider = others.iter().filter(|policy| policy.owner().is_none() && policy.enabled && policy.rules.iter().any(|rule| rule.exceeds(&connections, &members)));
        let missing = connections.iter().filter(|connection| !granted.contains_key(connection));
        let wider = wider.map(|policy| policy.name.clone()).collect();
        if !is_applied {
            return Ok(Rules { missing: missing.chain(&unlisted).cloned().collect(), obsolete: outdated.map(|policy| policy.name.clone()).collect(), wider, external: None });
        }
        let additions = missing.map(async |connection| {
            let policy = json!({ "name": connection.to_string(), "description": Owner::inscribe(None, owner), "enabled": true, "rules": [Rule::from(connection)] });
            let created = self.api.write::<Policy>(Method::POST, ["policies"], &policy).await?;
            created.grants(connection).ok_or_else(|| PROVIDER.refuse(connection, "NetBird recorded another rule than the one it was sent").unconfirmed())
        });
        Mutations::new().then_each(additions).then_each(outdated.map(|policy| self.api.delete(["policies", &policy.id]))).await?;
        Ok(Rules { missing: unlisted, wider, ..Rules::default() })
    }
}

impl Client {
    pub(super) async fn require_unlinked(&self, peer: &str) -> Result<(), ProviderError> {
        #[derive(Deserialize)]
        struct Holder {
            name: String,
            #[serde(alias = "targets")]
            peers: Vec<Member>,
        }
        #[derive(Deserialize)]
        struct Member {
            #[serde(alias = "target_id")]
            peer_id: String,
        }
        let (policies, exit_nodes, services) =
            join3(self.api.get::<Vec<Policy>>(["policies"], &[]), self.api.find::<Vec<Holder>>(["exit-nodes"]), self.api.find::<Vec<Holder>>(["reverse-proxies", "services"])).await;
        let named = Some(Target::peer(peer));
        let policies = policies?.into_iter().filter(|policy| policy.owner().is_none() && policy.rules.iter().any(|rule| [&rule.source, &rule.destination].contains(&&named)));
        let holding = |holders: Option<Vec<Holder>>| holders.into_iter().flatten().filter(move |holder| holder.peers.iter().any(|member| member.peer_id == peer));
        let nodes = iter::chain(policies.map(|policy| format!("the policy {}", policy.name)), holding(exit_nodes?).map(|node| format!("the exit node {}", node.name)));
        match iter::chain(nodes, holding(services?).map(|service| format!("the service {}", service.name))).collect::<Vec<_>>().as_slice() {
            [] => Ok(()),
            links => Err(PROVIDER.refuse(format_args!("the peer {peer}, which {} name", links.iter().format(", ")), "take the peer out of them first, as NetBird would delete or refuse them")),
        }
    }
}
