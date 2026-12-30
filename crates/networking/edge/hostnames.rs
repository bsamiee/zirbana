use serde::{Deserialize, Serialize};
use zirbana_accounts::ProviderError;
use zirbana_certificates::{Domain, InvalidName};

use crate::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::AsRef, derive_more::Display)]
#[as_ref(str)]
#[serde(from = "Option<String>")]
pub(crate) struct Hostname(String);

impl Hostname {
    const EVERY: &str = "*";

    pub(crate) fn parse(name: &str) -> Result<Self, ProviderError> {
        match name {
            Self::EVERY => Ok(Self::default()),
            name => domain(name).map(|domain| Self(domain.to_string())),
        }
    }

    pub(crate) fn is_every(&self) -> bool { self.0 == Self::EVERY }

    pub(crate) fn covers(&self, name: &Self) -> bool { self.0.strip_prefix('*').map_or(self == name, |suffix| name.0.ends_with(suffix)) }
}

impl Default for Hostname {
    fn default() -> Self { Self(Self::EVERY.to_owned()) }
}

impl From<Option<String>> for Hostname {
    fn from(name: Option<String>) -> Self { name.filter(|name| !name.is_empty()).map_or_else(Self::default, |name| Self::parse(&name).unwrap_or(Self(name))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn domain(name: &str) -> Result<Domain, ProviderError> { name.parse().map_err(|_: InvalidName| PROVIDER.refuse(name, "a hostname is a domain name, with `*` as its first label alone")) }
