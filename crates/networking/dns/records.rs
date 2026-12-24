use core::fmt;
use core::net::IpAddr;
use core::str::FromStr;
use std::collections::BTreeSet;

use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, MX, NS, PTR, SRV, SVCB, TXT};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::errors::DnsError;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(any(feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
pub(crate) mod fields;
#[cfg(any(feature = "aws", feature = "google"))]
pub(crate) mod native;
pub(crate) mod presentation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ttl {
    Automatic,
    Seconds(u32),
}

impl Ttl {
    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn seconds(self, key: &RecordKey) -> Result<u32, DnsError> {
        match self {
            Self::Seconds(seconds) => Ok(seconds),
            Self::Automatic => Err(DnsError::unsupported(key)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr)]
pub struct RecordKey {
    pub name: Name,
    pub kind: RecordType,
}

impl RecordKey {
    #[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
    pub(crate) fn within(apex: &Name, name: &str, kind: &str) -> Result<Self, DnsError> {
        let name = match name {
            "@" => Ok(apex.clone()),
            name if name.ends_with('.') => absolute(name),
            name => absolute(&format!("{name}.{apex}")),
        };
        Ok(Self { name: name?, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) })
    }
}

impl fmt::Display for RecordKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{} {}", self.name.to_ascii(), self.kind) }
}

impl FromStr for RecordKey {
    type Err = DnsError;

    fn from_str(text: &str) -> Result<Self, DnsError> {
        let (name, kind) = text.rsplit_once(' ').ok_or_else(|| DnsError::refused(text, "a record key has a name and a type"))?;
        Ok(Self { name: absolute(name)?, kind: kind.parse().map_err(DnsError::protocol("read the record type"))? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "Text", into = "Text")]
pub struct RecordSet {
    key: RecordKey,
    ttl: Ttl,
    proxied: bool,
    values: BTreeSet<RData>,
}

#[derive(Serialize, Deserialize)]
struct Text {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ttl: Option<u32>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    proxied: bool,
    values: Vec<String>,
}

impl From<RecordSet> for Text {
    fn from(RecordSet { key, ttl, proxied, values }: RecordSet) -> Self {
        let ttl = match ttl {
            Ttl::Automatic => None,
            Ttl::Seconds(seconds) => Some(seconds),
        };
        Self { name: key.name.to_ascii(), kind: key.kind.to_string(), ttl, proxied, values: values.iter().map(presentation::presentation).collect() }
    }
}

impl TryFrom<Text> for RecordSet {
    type Error = DnsError;

    fn try_from(Text { name, kind, ttl, proxied, values }: Text) -> Result<Self, DnsError> {
        let ttl = ttl.map_or(Ttl::Automatic, Ttl::Seconds);
        let set = Self::parse(&name, &kind, ttl, values.iter().map(String::as_str))?;
        if proxied { set.proxied()?.with_ttl(ttl) } else { Ok(set) }
    }
}

impl RecordSet {
    pub fn addresses(name: &str, ttl: Ttl, addresses: impl IntoIterator<Item = IpAddr>) -> Result<Vec<Self>, DnsError> {
        let host = absolute(name)?;
        let by_family = addresses.into_iter().map(RData::from).into_group_map_by(RData::record_type);
        by_family.into_iter().sorted_unstable_by_key(|(kind, _)| *kind).map(|(_, records)| Self::new(host.clone(), ttl, records)).collect()
    }

    pub fn parse<'text>(name: &str, kind: &str, ttl: Ttl, values: impl IntoIterator<Item = &'text str>) -> Result<Self, DnsError> {
        let key = RecordKey { name: absolute(name)?, kind: kind.parse().map_err(DnsError::protocol("read the record type"))? };
        let values = values.into_iter().map(|value| presentation::parse_value(&key, value, false)).collect::<Result<Vec<_>, _>>()?;
        Self::new(key.name, ttl, values)
    }

    pub fn new(name: Name, ttl: Ttl, values: impl IntoIterator<Item = RData>) -> Result<Self, DnsError> {
        let name = rooted(name)?;
        let mut values = values.into_iter().peekable();
        let kind = values.peek().ok_or_else(|| DnsError::refused(name.to_ascii(), "a record set needs a value"))?.record_type();
        let key = RecordKey { name, kind };
        is_supported(kind).ok_or_else(|| DnsError::unsupported(&key))?;
        let conflict = || DnsError::refused(&key, "its values conflict");
        let member = |value: RData| match value {
            value if value.record_type() != kind => Err(conflict()),
            RData::Unknown { .. } | RData::Update0(_) => Err(DnsError::unsupported(&key)),
            RData::TXT(text) if text.txt_data.is_empty() => Err(DnsError::unsupported(&key)),
            RData::TXT(text) => TXT::try_new(text.txt_data.into_iter()).map(RData::TXT).map_err(DnsError::protocol("decode DNS TXT data")),
            value => absolute_data(value),
        };
        let values = values.map(member).collect::<Result<BTreeSet<_>, _>>()?;
        (kind != RecordType::CNAME || values.len() == 1).ok_or_else(conflict)?;
        Ok(Self { key, ttl, proxied: false, values })
    }

    pub fn proxied(self) -> Result<Self, DnsError> {
        match self.key.kind {
            RecordType::A | RecordType::AAAA | RecordType::CNAME => Ok(Self { ttl: Ttl::Automatic, proxied: true, ..self }),
            _ => Err(DnsError::unsupported(&self.key)),
        }
    }

    pub fn with_ttl(self, ttl: Ttl) -> Result<Self, DnsError> {
        let is_kept = !self.proxied || ttl == Ttl::Automatic;
        is_kept.ok_or_else(|| DnsError::refused(&self.key, "the provider chooses the TTL of a proxied record set"))?;
        Ok(Self { ttl, ..self })
    }

    pub(crate) fn with_values(&self, values: BTreeSet<RData>) -> Self { Self { values, ..self.clone() } }

    pub(crate) fn is_part_of(&self, whole: &Self) -> bool { (self.ttl, self.proxied) == (whole.ttl, whole.proxied) && self.values.is_subset(&whole.values) }

    #[must_use]
    pub const fn key(&self) -> &RecordKey { &self.key }
    #[must_use]
    pub const fn ttl(&self) -> Ttl { self.ttl }
    #[must_use]
    pub const fn is_proxied(&self) -> bool { self.proxied }
    #[must_use]
    pub const fn values(&self) -> &BTreeSet<RData> { &self.values }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

pub(crate) fn absolute(name: &str) -> Result<Name, DnsError> {
    (!name.is_empty()).ok_or_else(|| DnsError::refused("a DNS name", "it is empty"))?;
    Name::from_str_relaxed(name).map_err(DnsError::protocol("read a DNS name")).and_then(rooted)
}

fn rooted(name: Name) -> Result<Name, DnsError> { name.append_domain(&Name::root()).map(|name| name.to_lowercase()).map_err(DnsError::protocol("make a DNS name absolute")) }

#[cfg(any(feature = "azure", feature = "digitalocean"))]
pub(crate) fn relative(name: &Name, apex: &Name) -> Result<String, DnsError> {
    match name.iter().len().saturating_sub(apex.iter().len()) {
        0 => Ok("@".to_owned()),
        prefix => Name::from_labels(name.iter().take(prefix)).map(|label| label.to_ascii().trim_end_matches('.').to_owned()).map_err(DnsError::protocol("form a record name relative to its zone")),
    }
}

// --- [VALUES]

pub(crate) fn absolute_data(value: RData) -> Result<RData, DnsError> {
    let service = |mut record: SVCB| {
        record.target_name = rooted(record.target_name)?;
        Ok(record)
    };
    match value {
        RData::CNAME(CNAME(target)) => rooted(target).map(|target| RData::CNAME(CNAME(target))),
        RData::NS(NS(target)) => rooted(target).map(|target| RData::NS(NS(target))),
        RData::PTR(PTR(target)) => rooted(target).map(|target| RData::PTR(PTR(target))),
        RData::MX(value) => rooted(value.exchange).map(|exchange| RData::MX(MX::new(value.preference, exchange))),
        RData::SRV(value) => rooted(value.target).map(|target| RData::SRV(SRV::new(value.priority, value.weight, value.port, target))),
        RData::SVCB(value) => service(value).map(RData::SVCB),
        RData::HTTPS(HTTPS(value)) => service(value).map(|value| RData::HTTPS(HTTPS(value))),
        RData::CAA(mut value) => {
            value.tag.make_ascii_lowercase();
            Ok(RData::CAA(value))
        }
        value => Ok(value),
    }
}

pub(crate) const fn is_supported(kind: RecordType) -> bool {
    use RecordType::{A, AAAA, CAA, CNAME, HTTPS, MX, NS, PTR, SRV, SVCB, TXT};
    matches!(kind, A | AAAA | CAA | CNAME | HTTPS | MX | NS | PTR | SRV | SVCB | TXT)
}
