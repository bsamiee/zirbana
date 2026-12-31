use core::iter;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::{join, join3};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use serde_with::DefaultOnNull;
use uuid::Uuid;
use zirbana_accounts::{Mutations, Owner, ProviderError};

use super::{Client, PROVIDER, PeerDetails, Reference, Target};
use crate::access::{Ports, Protocol, Rules};
use crate::control_plane::{Access, Difference, Policies, Rule};
use crate::mesh::Revision;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Policy {
    id: String,
    name: String,
    description: Option<String>,
    enabled: bool,
    rules: Vec<PolicyRule>,
}

#[serde_with::apply(Vec => #[serde_as(as = "DefaultOnNull")] #[serde(default)])]
#[serde_with::serde_as]
#[derive(Deserialize)]
struct PolicyRule {
    enabled: bool,
    action: Action,
    bidirectional: bool,
    protocol: String,
    ports: Vec<String>,
    port_ranges: Vec<PortRange>,
    sources: Vec<Reference>,
    #[serde(rename = "sourceResource")]
    source: Option<Target>,
    destinations: Vec<Reference>,
    #[serde(rename = "destinationResource")]
    destination: Option<Target>,
}

#[derive(Deserialize, derive_more::Display)]
#[display("{start}-{end}")]
struct PortRange {
    start: u16,
    end: u16,
}

#[derive(PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Accept,
    Drop,
}

impl Policy {
    fn owner(&self) -> Option<Uuid> { Owner::inscribed(self.description.as_deref()?)?.request() }

    fn read(self, peers: &[PeerDetails]) -> Rule {
        let open = self.rules.iter().filter(|rule| self.enabled && rule.enabled && rule.action == Action::Accept);
        let openings = open.flat_map(|rule| {
            let [from, to] = [(&rule.sources, &rule.source), (&rule.destinations, &rule.destination)].map(|(groups, target)| {
                let is_grouped = |peer: &PeerDetails| peer.groups.iter().flatten().any(|group| groups.iter().any(|selected| selected.id == group.id));
                peers.iter().filter(|peer| *target == Some(Target::peer(&peer.id)) || is_grouped(peer)).map(|peer| peer.id.clone()).collect::<BTreeSet<_>>()
            });
            let ports = iter::chain(rule.ports.iter().cloned(), rule.port_ranges.iter().map(ToString::to_string)).collect::<Vec<_>>();
            let protocols = match rule.protocol.as_str() {
                "netbird-ssh" => Some(vec![Protocol::Tcp(22.into())]),
                name => Protocol::read(name, ports.iter().map(String::as_str)),
            };
            let back = rule.bidirectional.then(|| [to.clone(), from.clone()]);
            iter::chain([[from, to]], back).map(move |ends| (ends, protocols.clone().unwrap_or_else(|| vec![Protocol::Any])))
        });
        Rule { owner: self.owner(), openings: openings.collect(), id: self.id, name: self.name }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Policies for Client {
    type Document = ();

    async fn access(&self) -> Result<Access<()>, ProviderError> {
        let (peers, policies) = join(self.api.get::<Vec<PeerDetails>>(["peers"], &[]), self.api.get::<Vec<Policy>>(["policies"], &[])).await;
        let peers = peers?;
        let rules = policies?.into_iter().map(|policy| policy.read(&peers)).collect();
        Ok(Access { peers: peers.into_iter().map(|peer| (peer.id, peer.ipv6.into_iter().chain([peer.ip]).collect())).collect(), rules, document: () })
    }

    async fn write(&self, _: &Access<()>, Difference { owner, missing, obsolete, .. }: Difference<'_>, rules: Rules) -> Result<Revision<'_>, ProviderError> {
        let additions = missing.into_iter().map(|way| {
            let ((protocol, ports), name) = (way.protocol.wire(), way.to_string());
            let ranges = ports.filter(|ports| *ports != Ports::ALL).map(|ports| json!([{ "start": ports.first(), "end": ports.last() }]));
            let rule = json!({
                "name": name, "enabled": true, "action": "accept", "bidirectional": false, "protocol": protocol.unwrap_or("all"), "port_ranges": ranges,
                "sourceResource": Target::peer(way.from), "destinationResource": Target::peer(way.to),
            });
            let policy = json!({ "name": name, "description": Owner::inscribe(None, owner), "enabled": true, "rules": [rule] });
            async move { self.api.submit(Method::POST, ["policies"], Some(&policy)).await }
        });
        let removals = obsolete.into_iter().map(|rule| {
            let id = rule.id.clone();
            async move { self.api.delete(["policies", &id]).await }
        });
        Ok(Revision { rules, write: Some(Mutations::new().then_each(additions).then_each(removals)) })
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
