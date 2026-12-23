use core::fmt;
use core::net::IpAddr;
use std::collections::BTreeSet;

use hickory_resolver::proto::ProtoError;
use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, MX, NS, PTR, SRV, SVCB};
pub use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::errors::DnsError;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "reconciliation")]
pub(crate) mod presentation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RecordKey {
    pub name: Name,
    pub kind: RecordType,
}

impl fmt::Display for RecordKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{} {}", self.name, self.kind) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct RecordSet {
    key: RecordKey,
    ttl: Ttl,
    proxied: bool,
    values: BTreeSet<RData>,
}

impl<'de> Deserialize<'de> for RecordSet {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Fields {
            key: RecordKey,
            ttl: Ttl,
            proxied: bool,
            values: BTreeSet<RData>,
        }

        let Fields { key, ttl, proxied, values } = Fields::deserialize(decoder)?;
        let records = Self::new(key.name.clone(), ttl, values).and_then(|set| if proxied { set.proxied() } else { Ok(set) }).map_err(serde::de::Error::custom)?;
        (records.key == key && records.ttl == ttl).then_some(records).ok_or_else(|| serde::de::Error::custom("record type or TTL disagrees with its values"))
    }
}

impl RecordSet {
    pub fn addresses(name: Name, ttl: Ttl, addresses: impl IntoIterator<Item = IpAddr>) -> Result<Vec<Self>, DnsError> {
        let by_family = addresses.into_iter().map(RData::from).into_group_map_by(RData::record_type);
        by_family.into_iter().sorted_unstable_by_key(|(kind, _)| *kind).map(move |(_, records)| Self::new(name.clone(), ttl, records)).collect()
    }

    pub fn cname(name: Name, ttl: Ttl, target: Name) -> Result<Self, DnsError> { Self::new(name, ttl, [RData::CNAME(CNAME(target))]) }

    pub fn new(name: Name, ttl: Ttl, values: impl IntoIterator<Item = RData>) -> Result<Self, DnsError> {
        let name = name.append_domain(&Name::root()).map(|name| name.to_lowercase()).map_err(DnsError::protocol("make the record name absolute"))?;
        let values = values.into_iter().map(absolute_data).collect::<Result<BTreeSet<_>, _>>()?;
        let kind = values.first().ok_or_else(|| DnsError::refused(&name, "a record set needs a value"))?.record_type();
        let key = RecordKey { name, kind };
        values.iter().all(|value| value.record_type() == kind).ok_or_else(|| DnsError::refused(&key, "its values conflict"))?;
        match kind {
            RecordType::CNAME if values.len() != 1 => Err(DnsError::refused(&key, "its values conflict")),
            RecordType::TXT if values.iter().any(|value| matches!(value, RData::TXT(chars) if chars.txt_data.is_empty())) => Err(DnsError::unsupported(&key)),
            kind if supported(kind) => Ok(()),
            _ => Err(DnsError::unsupported(&key)),
        }?;
        Ok(Self { key, ttl, proxied: false, values })
    }

    pub fn proxied(self) -> Result<Self, DnsError> {
        match self.key.kind {
            RecordType::A | RecordType::AAAA | RecordType::CNAME => Ok(Self { ttl: Ttl::Automatic, proxied: true, ..self }),
            _ => Err(DnsError::unsupported(&self.key)),
        }
    }

    #[cfg(feature = "reconciliation")]
    pub(crate) fn with_values(&self, values: BTreeSet<RData>) -> Self { Self { values, ..self.clone() } }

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

pub(crate) fn absolute(name: &str) -> Result<Name, ProtoError> {
    (!name.is_empty()).ok_or_else(|| ProtoError::from("empty DNS name"))?;
    Name::from_ascii(name).map(|mut name| {
        name.set_fqdn(true);
        name
    })
}

#[cfg(any(feature = "azure", feature = "digitalocean"))]
pub(crate) fn relative(name: &Name, apex: &Name) -> Result<String, DnsError> {
    let invalid = DnsError::protocol("form a record name relative to its zone");
    apex.zone_of(name).ok_or_else(|| invalid(ProtoError::from(format!("{name} is outside zone {apex}"))))?;
    match name.iter().len() - apex.iter().len() {
        0 => Ok("@".to_owned()),
        prefix => Name::from_labels(name.iter().take(prefix)).map_err(invalid).map(|name| {
            let text = name.to_ascii();
            text.strip_suffix('.').unwrap_or(&text).to_owned()
        }),
    }
}

// --- [VALUES]

pub(crate) fn absolute_data(value: RData) -> Result<RData, DnsError> {
    let root = |name: Name| name.append_domain(&Name::root()).map(|name| name.to_lowercase()).map_err(DnsError::protocol("make the record target absolute"));
    let svcb = |mut record: SVCB| {
        record.target_name = root(record.target_name)?;
        Ok(record)
    };
    match value {
        RData::CNAME(CNAME(target)) => root(target).map(|target| RData::CNAME(CNAME(target))),
        RData::NS(NS(target)) => root(target).map(|target| RData::NS(NS(target))),
        RData::PTR(PTR(target)) => root(target).map(|target| RData::PTR(PTR(target))),
        RData::MX(value) => root(value.exchange).map(|exchange| RData::MX(MX::new(value.preference, exchange))),
        RData::SRV(value) => root(value.target).map(|target| RData::SRV(SRV::new(value.priority, value.weight, value.port, target))),
        RData::SVCB(value) => svcb(value).map(RData::SVCB),
        RData::HTTPS(HTTPS(value)) => svcb(value).map(|value| RData::HTTPS(HTTPS(value))),
        RData::CAA(mut value) => {
            value.tag.make_ascii_lowercase();
            Ok(RData::CAA(value))
        }
        value => Ok(value),
    }
}

pub(crate) const fn supported(kind: RecordType) -> bool {
    matches!(
        kind,
        RecordType::A
            | RecordType::AAAA
            | RecordType::CAA
            | RecordType::CNAME
            | RecordType::HTTPS
            | RecordType::MX
            | RecordType::NS
            | RecordType::PTR
            | RecordType::SRV
            | RecordType::SVCB
            | RecordType::TXT
    )
}
