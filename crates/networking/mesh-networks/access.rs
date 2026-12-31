use core::{fmt, net::IpAddr};
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_accounts::Identity;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::From)]
#[serde(rename_all = "camelCase")]
pub enum Caller {
    Member(Identity),
    At(IpAddr),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Connection<Source = Identity> {
    pub from: Source,
    pub to: Identity,
    pub protocol: Protocol,
    pub first_port: u16,
    pub last_port: u16,
}

impl fmt::Display for Connection {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{} to {} on {}", self.from.id, self.to.id, self.opening()) }
}

impl Connection {
    pub(crate) fn opening(&self) -> String { format!("{}:{}", self.protocol, [self.first_port, self.last_port].iter().dedup().format("-")) }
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_firewall::Protocol;
