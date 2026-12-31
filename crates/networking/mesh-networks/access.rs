use core::net::IpAddr;
use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use zirbana_accounts::Identity;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From)]
#[serde(rename_all = "camelCase")]
pub enum Caller {
    #[display("{}", _0.id)]
    Member(Identity),
    At(IpAddr),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[display("{from} to {} on {protocol}", to.id)]
pub struct Connection {
    pub from: Caller,
    pub to: Identity,
    pub protocol: Protocol,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalPolicy {
    pub link: Option<String>,
    pub additions: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    pub missing: BTreeSet<Connection>,
    pub unlisted: BTreeSet<Connection>,
    pub obsolete: BTreeSet<String>,
    pub wider: BTreeSet<String>,
    pub external: Option<ExternalPolicy>,
}

impl Rules {
    pub const fn is_current(&self) -> bool { self.missing.is_empty() && self.unlisted.is_empty() && self.obsolete.is_empty() }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_reachability::rules::{Ports, Protocol};
