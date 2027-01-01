use core::net::IpAddr;
use core::str::FromStr;

use rustls_pki_types::DnsName;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Host;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, derive_more::Display, derive_more::From)]
pub enum SubjectName {
    Dns(Domain),
    Ip(IpAddr),
}

impl SubjectName {
    pub fn covers(&self, name: &Self) -> bool {
        match (self, name) {
            (Self::Dns(own), Self::Dns(domain)) => own.covers(domain),
            (Self::Dns(_) | Self::Ip(_), _) => self == name,
        }
    }
}

impl FromStr for SubjectName {
    type Err = InvalidName;

    fn from_str(text: &str) -> Result<Self, InvalidName> { text.parse().map(Self::Ip).or_else(|_| text.parse().map(Self::Dns)) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, derive_more::AsRef, derive_more::Display)]
#[as_ref(str)]
pub struct Domain(String);

impl Domain {
    pub fn covers(&self, name: &Self) -> bool { self == name || matches!((self.0.split_once('.'), name.0.split_once('.')), (Some(("*", zone)), Some((_, parent))) if zone == parent) }
    pub fn is_wildcard(&self) -> bool { self.0.starts_with("*.") }
    pub fn validation_name(&self) -> String { format!("_acme-challenge.{}", self.base()) }

    pub(crate) fn base(&self) -> &str { self.0.strip_prefix("*.").unwrap_or(&self.0) }
}

impl FromStr for Domain {
    type Err = InvalidName;

    fn from_str(text: &str) -> Result<Self, InvalidName> {
        let relative = text.strip_suffix('.').unwrap_or(text);
        let (wildcard, host) = relative.strip_prefix("*.").map_or(("", relative), |zone| ("*.", zone));
        match Host::parse(host) {
            Ok(Host::Domain(name)) if !name.ends_with('.') && DnsName::try_from(name.as_str()).is_ok() && (wildcard.is_empty() || name.contains('.')) => Ok(Self(format!("{wildcard}{name}"))),
            Ok(_) | Err(_) => Err(InvalidName(text.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no DNS name")]
pub struct InvalidName(String);
