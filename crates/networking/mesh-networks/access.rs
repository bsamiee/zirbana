use core::{cmp::Ordering, fmt::Debug, ops::RangeInclusive};
use std::collections::BTreeSet;

use async_trait::async_trait;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::{Identity, ProviderError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Protocol {
    Tcp,
    Udp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[display("{} to {} on {}", from.id, to.id, self.opening())]
pub struct Connection {
    pub from: Identity,
    pub to: Identity,
    pub protocol: Protocol,
    pub ports: RangeInclusive<u16>,
}

impl Connection {
    pub(crate) fn opening(&self) -> String { format!("{}:{}", self.protocol, [self.ports.start(), self.ports.end()].into_iter().dedup().format("-")) }

    const fn key(&self) -> (&Identity, &Identity, Protocol, u16, u16) { (&self.from, &self.to, self.protocol, *self.ports.start(), *self.ports.end()) }
}

impl Ord for Connection {
    fn cmp(&self, other: &Self) -> Ordering { self.key().cmp(&other.key()) }
}

impl PartialOrd for Connection {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalPolicy {
    pub link: Option<String>,
    pub additions: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    pub missing: BTreeSet<Connection>,
    pub obsolete: BTreeSet<String>,
    pub wider: BTreeSet<String>,
    pub external: Option<ExternalPolicy>,
}

#[async_trait]
pub trait Policies: Debug + Send + Sync {
    async fn compare(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError>;

    async fn reconcile(&self, owner: Uuid, connections: &BTreeSet<Connection>) -> Result<Rules, ProviderError>;
}
