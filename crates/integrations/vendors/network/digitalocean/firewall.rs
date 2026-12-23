use std::collections::BTreeSet;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;

use super::{Account, missing, refuse, selected, unique};
use crate::account::Provider;
use crate::errors::VendorsError;

// --- [POLICY] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Firewall {
    pub id: Uuid,
    pub name: String,
    pub status: FirewallStatus,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub droplet_ids: BTreeSet<u64>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub tags: BTreeSet<String>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub inbound_rules: BTreeSet<FirewallRule>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub outbound_rules: BTreeSet<FirewallRule>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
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

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FirewallPeers {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub addresses: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub droplet_ids: BTreeSet<u64>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub kubernetes_ids: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub load_balancer_uids: BTreeSet<Uuid>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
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
    pub fn applied(&self, firewall: &Firewall) -> bool { firewall.status == FirewallStatus::Succeeded && firewall.pending_changes.is_empty() && self.matches(firewall) }

    fn matches(&self, firewall: &Firewall) -> bool {
        let Self { name, droplet_ids, tags, inbound_rules, outbound_rules } = *self;
        name == firewall.name.as_str()
            && droplet_ids == &firewall.droplet_ids
            && tags == &firewall.tags
            && inbound_rules == &firewall.inbound_rules
            && outbound_rules == &firewall.outbound_rules
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const PATH: &str = "firewalls";

impl Account {
    pub async fn firewall(&self, id: Uuid) -> Result<Option<Firewall>, VendorsError> { selected(id, self.read::<Firewall>([PATH, &id.to_string()]).await?, |found| found.id) }

    pub async fn find_firewall(&self, name: &str) -> Result<Option<Firewall>, VendorsError> { unique(name, self.list::<Firewall>([PATH]).await?.into_iter().filter(|firewall| firewall.name == name)) }

    pub async fn write_firewall(&self, known: Option<&Firewall>, policy: &FirewallPolicy<'_>) -> Result<Firewall, VendorsError> {
        match known {
            None => {
                let created: Firewall = self.write(Method::POST, [PATH], policy).await?;
                (created.name == policy.name).then_some(created).ok_or_else(|| missing(policy.name).unconfirmed())
            }
            Some(known) => {
                let id = self.firewall_basis(known).await?.ok_or_else(|| VendorsError::MissingInstance { provider: Provider::Digitalocean, id: known.id.to_string() })?;
                match (policy.matches(known), known.status) {
                    (true, FirewallStatus::Failed) | (false, _) => {
                        let updated: Firewall = self.write(Method::PUT, [PATH, &id.to_string()], policy).await?;
                        (updated.id == id).then_some(updated).ok_or_else(|| missing(id).unconfirmed())
                    }
                    (true, _) => Ok(known.clone()),
                }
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
