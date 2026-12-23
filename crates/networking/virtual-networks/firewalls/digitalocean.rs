use core::str::FromStr;
use std::collections::BTreeSet;

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{Firewall, FirewallState, Peers, Policy, Rule};
use crate::networks::digitalocean::{identified, missing, parse_id, refused, unique};

// --- [VALUES] --------------------------------------------------------------------------

const PATH: &str = "firewalls";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Firewalls {
    pub client: Client,
}

impl Firewalls {
    pub async fn read(&self, id: &str) -> Result<Option<Firewall>, ProviderError> {
        let id = parse_id(id)?;
        let found = self.client.find::<Single>([PATH, &id.to_string()]).await?.map(|answer| answer.firewall);
        Ok(identified(id, found, |firewall| firewall.id)?.map(Firewall::from))
    }

    pub async fn list(&self) -> Result<Vec<Firewall>, ProviderError> {
        #[derive(Deserialize)]
        struct Listing {
            firewalls: Vec<Native>,
        }
        Ok(self.client.list([PATH], [], |page: Listing| page.firewalls).await?.into_iter().map(Firewall::from).collect())
    }

    pub async fn find(&self, name: &str) -> Result<Option<Firewall>, ProviderError> { unique(name, self.list().await?.into_iter().filter(|firewall| firewall.policy.name == name)) }

    pub async fn create(&self, policy: &Policy) -> Result<Firewall, ProviderError> {
        let created = Firewall::from(self.client.write::<Single>(Method::POST, [PATH], &Body::try_from(policy)?).await?.firewall);
        if created.policy.name == policy.name { Ok(created) } else { Err(missing(&policy.name).unconfirmed()) }
    }

    pub async fn update(&self, known: &Firewall, policy: &Policy) -> Result<Firewall, ProviderError> {
        self.is_current(known).await?.ok_or_else(|| refused(&known.id, "the firewall no longer exists"))?;
        if known.policy == *policy && known.state != FirewallState::Failed {
            return Ok(known.clone());
        }
        let updated = Firewall::from(self.client.write::<Single>(Method::PUT, [PATH, &known.id], &Body::try_from(policy)?).await?.firewall);
        if updated.id == known.id { Ok(updated) } else { Err(missing(&known.id).unconfirmed()) }
    }

    pub async fn delete(&self, known: &Firewall) -> Result<(), ProviderError> { if self.is_current(known).await? { self.client.delete([PATH, &known.id]).await } else { Ok(()) } }

    async fn is_current(&self, known: &Firewall) -> Result<bool, ProviderError> {
        match self.read(&known.id).await? {
            None => Ok(false),
            Some(current) if current == *known => Ok(true),
            Some(_) => Err(refused(&known.policy.name, "the firewall changed after it was observed")),
        }
    }
}

#[derive(Deserialize)]
struct Single {
    firewall: Native,
}

#[serde_as]
#[derive(Deserialize)]
struct Native {
    id: Uuid,
    status: Status,
    #[serde(flatten)]
    body: Body,
    #[serde(default)]
    #[serde_as(as = "DefaultOnNull")]
    pending_changes: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Waiting,
    Succeeded,
    Failed,
    #[serde(other)]
    Unknown,
}

impl From<Native> for Firewall {
    fn from(native: Native) -> Self {
        let state = match native.status {
            Status::Succeeded if native.pending_changes.is_empty() => FirewallState::Applied,
            Status::Succeeded | Status::Waiting => FirewallState::Pending,
            Status::Failed => FirewallState::Failed,
            Status::Unknown => FirewallState::Unknown,
        };
        Self { id: native.id.to_string(), state, policy: native.body.into() }
    }
}

#[serde_as]
#[derive(Serialize, Deserialize)]
struct Body {
    name: String,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    droplet_ids: BTreeSet<u64>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    tags: BTreeSet<String>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    inbound_rules: Vec<InboundRule>,
    #[serde(default)]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    outbound_rules: Vec<OutboundRule>,
}

impl From<Body> for Policy {
    fn from(native: Body) -> Self {
        Self {
            name: native.name,
            machines: texts(native.droplet_ids),
            tags: native.tags,
            inbound: native.inbound_rules.into_iter().map(|rule| Rule { protocol: rule.protocol, ports: rule.ports, peers: rule.sources.into() }).collect(),
            outbound: native.outbound_rules.into_iter().map(|rule| Rule { protocol: rule.protocol, ports: rule.ports, peers: rule.destinations.into() }).collect(),
        }
    }
}

impl TryFrom<&Policy> for Body {
    type Error = ProviderError;

    fn try_from(policy: &Policy) -> Result<Self, Self::Error> {
        let inbound = policy.inbound.iter().map(|rule| Ok(InboundRule { protocol: rule.protocol.clone(), ports: rule.ports.clone(), sources: (&rule.peers).try_into()? }));
        let outbound = policy.outbound.iter().map(|rule| Ok(OutboundRule { protocol: rule.protocol.clone(), ports: rule.ports.clone(), destinations: (&rule.peers).try_into()? }));
        Ok(Self {
            name: policy.name.clone(),
            droplet_ids: parsed(&policy.machines)?,
            tags: policy.tags.clone(),
            inbound_rules: inbound.collect::<Result<_, ProviderError>>()?,
            outbound_rules: outbound.collect::<Result<_, ProviderError>>()?,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct InboundRule {
    protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ports: Option<String>,
    #[serde(default)]
    sources: Targets,
}

#[derive(Serialize, Deserialize)]
struct OutboundRule {
    protocol: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ports: Option<String>,
    #[serde(default)]
    destinations: Targets,
}

#[serde_as]
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Targets {
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    addresses: BTreeSet<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    droplet_ids: BTreeSet<u64>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    kubernetes_ids: BTreeSet<Uuid>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    load_balancer_uids: BTreeSet<Uuid>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    #[serde_as(deserialize_as = "DefaultOnNull")]
    tags: BTreeSet<String>,
}

impl From<Targets> for Peers {
    fn from(native: Targets) -> Self {
        Self { addresses: native.addresses, machines: texts(native.droplet_ids), clusters: texts(native.kubernetes_ids), load_balancers: texts(native.load_balancer_uids), tags: native.tags }
    }
}

impl TryFrom<&Peers> for Targets {
    type Error = ProviderError;

    fn try_from(peers: &Peers) -> Result<Self, Self::Error> {
        Ok(Self {
            addresses: peers.addresses.clone(),
            droplet_ids: parsed(&peers.machines)?,
            kubernetes_ids: parsed(&peers.clusters)?,
            load_balancer_uids: parsed(&peers.load_balancers)?,
            tags: peers.tags.clone(),
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn texts(ids: impl IntoIterator<Item: ToString>) -> BTreeSet<String> { ids.into_iter().map(|id| id.to_string()).collect() }

fn parsed<T>(ids: &BTreeSet<String>) -> Result<BTreeSet<T>, ProviderError>
where T: FromStr<Err: core::error::Error + Send + Sync + 'static> + Ord {
    ids.iter().map(|id| id.parse()).collect::<Result<_, _>>().map_err(ProviderError::sdk(Provider::Digitalocean, "decode a firewall member's ID"))
}
