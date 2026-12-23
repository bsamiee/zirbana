use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "digitalocean")]
pub mod digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    pub id: String,
    pub state: FirewallState,
    pub policy: Policy,
}

impl Firewall {
    #[must_use]
    pub fn applies(&self, policy: &Policy) -> bool { self.state == FirewallState::Applied && self.policy == *policy }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FirewallState {
    Pending,
    Applied,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Policy {
    pub name: String,
    pub machines: BTreeSet<String>,
    pub tags: BTreeSet<String>,
    pub inbound: BTreeSet<Rule>,
    pub outbound: BTreeSet<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Rule {
    pub protocol: String,
    pub ports: Option<String>,
    pub peers: Peers,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Peers {
    pub addresses: BTreeSet<String>,
    pub machines: BTreeSet<String>,
    pub clusters: BTreeSet<String>,
    pub load_balancers: BTreeSet<String>,
    pub tags: BTreeSet<String>,
}
