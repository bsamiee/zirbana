use std::collections::BTreeSet;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "firewalls";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Firewalls {
    pub client: Client,
}

impl Firewalls {
    pub async fn read(&self, id: &str) -> Result<Option<Firewall>, ProviderError> { self.client.find::<Single>([PATH, id]).await.map(|found| found.map(|answer| answer.firewall)) }

    pub async fn list(&self) -> Result<Vec<Firewall>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            firewalls: Vec<Firewall>,
        }
        self.client.list([PATH], [], |page: Listing| page.firewalls).await
    }

    pub async fn create(&self, policy: &Policy) -> Result<Firewall, ProviderError> { self.client.write::<Single>(Method::POST, [PATH], policy).await.map(|created| created.firewall) }

    pub async fn update(&self, known: &Firewall, policy: &Policy) -> Result<Firewall, ProviderError> {
        self.is_current(known).await?.ok_or_else(|| ProviderError::configuration(Provider::Digitalocean, &known.id, "the firewall no longer exists"))?;
        if known.policy == *policy && known.status != Status::Failed {
            return Ok(known.clone());
        }
        self.client.write::<Single>(Method::PUT, [PATH, &known.id], policy).await.map(|updated| updated.firewall)
    }

    pub async fn delete(&self, known: &Firewall) -> Result<(), ProviderError> { if self.is_current(known).await? { self.client.delete([PATH, &known.id]).await } else { Ok(()) } }

    async fn is_current(&self, known: &Firewall) -> Result<bool, ProviderError> {
        let found = self.read(&known.id).await?;
        found.as_ref().is_none_or(|found| found.policy == known.policy).ok_or_else(|| ProviderError::configuration(Provider::Digitalocean, &known.id, "the firewall changed after it was observed"))?;
        Ok(found.is_some())
    }
}

#[derive(Deserialize)]
struct Single {
    firewall: Firewall,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Firewall {
    pub id: String,
    pub status: Status,
    #[serde(flatten)]
    pub policy: Policy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Waiting,
    Succeeded,
    Failed,
    #[serde(other)]
    Unknown,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub name: String,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub droplet_ids: BTreeSet<u64>,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub tags: BTreeSet<String>,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub inbound_rules: BTreeSet<InboundRule>,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub outbound_rules: BTreeSet<OutboundRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct InboundRule {
    pub protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ports: Option<String>,
    pub sources: Peers,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OutboundRule {
    pub protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ports: Option<String>,
    pub destinations: Peers,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default)]
pub struct Peers {
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub addresses: BTreeSet<String>,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub droplet_ids: BTreeSet<u64>,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub kubernetes_ids: BTreeSet<String>,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub load_balancer_uids: BTreeSet<String>,
    #[serde_as(deserialize_as = "DefaultOnNull")]
    pub tags: BTreeSet<String>,
}
