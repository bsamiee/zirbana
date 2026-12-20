use std::collections::BTreeSet;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Account, missing, refuse, unique};
use crate::error::VendorsError;

// --- [POLICY] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    pub id: Uuid,
    pub name: String,
    pub status: FirewallStatus,
    #[serde(default)]
    pub droplet_ids: BTreeSet<u64>,
    #[serde(default)]
    pub tags: BTreeSet<String>,
    #[serde(default)]
    pub inbound_rules: BTreeSet<FirewallRule>,
    #[serde(default)]
    pub outbound_rules: BTreeSet<FirewallRule>,
    #[serde(default)]
    pending_changes: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FirewallStatus {
    Waiting,
    Succeeded,
    Failed,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FirewallRule {
    pub protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ports: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<FirewallPeers>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destinations: Option<FirewallPeers>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FirewallPeers {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub addresses: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub droplet_ids: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub kubernetes_ids: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub load_balancer_uids: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub tags: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct FirewallPolicy<'rules> {
    pub name: &'rules str,
    pub droplet_ids: &'rules BTreeSet<u64>,
    pub tags: &'rules BTreeSet<String>,
    pub inbound_rules: &'rules BTreeSet<FirewallRule>,
    pub outbound_rules: &'rules BTreeSet<FirewallRule>,
}

impl<'rules> FirewallPolicy<'rules> {
    #[must_use]
    pub fn observed(firewall: &'rules Firewall) -> Self {
        Self { name: &firewall.name, droplet_ids: &firewall.droplet_ids, tags: &firewall.tags, inbound_rules: &firewall.inbound_rules, outbound_rules: &firewall.outbound_rules }
    }

    #[must_use]
    pub fn applied(&self, firewall: &'rules Firewall) -> bool { firewall.status == FirewallStatus::Succeeded && firewall.pending_changes.is_empty() && *self == Self::observed(firewall) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const PATH: &str = "firewalls";

impl Account {
    pub async fn firewall(&self, id: Uuid) -> Result<Option<Firewall>, VendorsError> {
        self.read::<Firewall>([PATH, &id.to_string()]).await?.map(|found| (found.id == id).then_some(found).ok_or_else(|| missing(id))).transpose()
    }

    pub async fn find_firewall(&self, name: &str) -> Result<Option<Firewall>, VendorsError> { unique(name, self.list::<Firewall>([PATH]).await?.into_iter().filter(|firewall| firewall.name == name)) }

    pub async fn write_firewall(&self, known: Option<&Firewall>, policy: &FirewallPolicy<'_>) -> Result<Firewall, VendorsError> {
        match known {
            None => self.write(Method::POST, [PATH], policy).await,
            Some(known) => {
                let id = self.firewall_basis(known).await?.ok_or_else(|| missing(policy.name))?;
                if *policy == FirewallPolicy::observed(known) { Ok(known.clone()) } else { self.write(Method::PUT, [PATH, &id.to_string()], policy).await }
            }
        }
    }

    pub async fn retire_firewall(&self, known: &Firewall) -> Result<(), VendorsError> {
        match self.firewall_basis(known).await? {
            None => Ok(()),
            Some(id) => self.remove([PATH, &id.to_string()]).await,
        }
    }

    async fn firewall_basis(&self, known: &Firewall) -> Result<Option<Uuid>, VendorsError> {
        match self.firewall(known.id).await? {
            None => Ok(None),
            Some(observed) if observed == *known => Ok(Some(known.id)),
            Some(_) => Err(refuse(&known.name, "the firewall changed after it was observed")),
        }
    }
}
