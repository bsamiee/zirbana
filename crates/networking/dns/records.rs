use core::fmt;
use core::net::IpAddr;
use core::str::FromStr;
use core::time::Duration;
use std::collections::BTreeSet;

use hickory_resolver::proto::rr::rdata::svcb::{Mandatory, SvcParamKey, SvcParamValue};
use hickory_resolver::proto::rr::rdata::{CNAME, HTTPS, MX, NS, PTR, SRV, SVCB};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use self::presentation::{TextForm, parse_value, presentation};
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
    #[must_use]
    pub const fn lifetime(self) -> Duration {
        match self {
            Self::Automatic => Duration::from_mins(5),
            Self::Seconds(seconds) => Duration::from_secs(1).saturating_mul(seconds),
        }
    }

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
    pub(crate) fn within(apex: &Name, name: &str, kind: &str, form: TextForm) -> Result<Self, DnsError> {
        let name = match name {
            "@" => apex.clone(),
            name => resolved(name, apex, form)?,
        };
        Ok(Self { name, kind: record_type(kind).unwrap_or(RecordType::ZERO) })
    }
}

impl fmt::Display for RecordKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, kind) = (TextForm::Zone.name(&self.name), <&str>::from(self.kind));
        match record_type(kind) {
            Ok(_) => write!(f, "{name} {kind}"),
            Err(_) => write!(f, "{name} TYPE{}", u16::from(self.kind)),
        }
    }
}

impl FromStr for RecordKey {
    type Err = DnsError;

    fn from_str(text: &str) -> Result<Self, DnsError> {
        let (name, kind) = text.rsplit_once(' ').ok_or_else(|| DnsError::refused(text, "a record key has a name and a type"))?;
        Ok(Self { name: absolute(name)?, kind: record_type(kind)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "Stored", into = "Stored")]
pub struct RecordSet {
    key: RecordKey,
    ttl: Ttl,
    proxied: bool,
    values: BTreeSet<RData>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ttl: Option<u32>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    proxied: bool,
    values: Vec<String>,
}

impl From<RecordSet> for Stored {
    fn from(RecordSet { key, ttl, proxied, values }: RecordSet) -> Self {
        let ttl = match ttl {
            Ttl::Automatic => None,
            Ttl::Seconds(seconds) => Some(seconds),
        };
        let values = values.iter().map(|value| presentation(value, TextForm::Zone)).collect();
        Self { name: TextForm::Zone.name(&key.name), kind: key.kind.to_string(), ttl, proxied, values }
    }
}

impl TryFrom<Stored> for RecordSet {
    type Error = DnsError;

    fn try_from(Stored { name, kind, ttl, proxied, values }: Stored) -> Result<Self, DnsError> {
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
        let key = RecordKey { name: absolute(name)?, kind: record_type(kind)? };
        let values = values.into_iter().map(|value| parse_value(&key, value, TextForm::Zone)).collect::<Result<Vec<_>, _>>()?;
        Self::new(key.name, ttl, values)
    }

    pub fn new(name: Name, ttl: Ttl, values: impl IntoIterator<Item = RData>) -> Result<Self, DnsError> {
        let name = rooted(name)?;
        let mut values = values.into_iter().peekable();
        let kind = values.peek().ok_or_else(|| DnsError::refused(TextForm::Zone.name(&name), "a record set needs a value"))?.record_type();
        let key = RecordKey { name, kind };
        is_supported(kind).ok_or_else(|| DnsError::unsupported(&key))?;
        let conflict = || DnsError::refused(&key, "its values conflict");
        let member = |value: RData| match value {
            value if value.record_type() != kind => Err(conflict()),
            RData::Unknown { .. } | RData::Update0(_) => Err(DnsError::unsupported(&key)),
            RData::TXT(text) if text.txt_data.is_empty() => Err(DnsError::refused(&key, "a TXT value needs a character string")),
            value => absolute_data(value).and_then(|value| storable(&key, value)),
        };
        let values = values.map(member).collect::<Result<BTreeSet<_>, _>>()?;
        (kind != RecordType::CNAME || values.len() == 1).ok_or_else(conflict)?;
        Self { key, ttl: Ttl::Automatic, proxied: false, values }.with_ttl(ttl)
    }

    pub fn proxied(self) -> Result<Self, DnsError> {
        match self.key.kind {
            RecordType::A | RecordType::AAAA | RecordType::CNAME => Ok(Self { ttl: Ttl::Automatic, proxied: true, ..self }),
            _ => Err(DnsError::unsupported(&self.key)),
        }
    }

    pub fn with_ttl(self, ttl: Ttl) -> Result<Self, DnsError> {
        match ttl {
            Ttl::Seconds(_) if self.proxied => Err(DnsError::refused(&self.key, "the provider chooses the TTL of a proxied record set")),
            Ttl::Seconds(seconds) if seconds > i32::MAX.cast_unsigned() => Err(DnsError::refused(&self.key, "resolvers read a TTL above 2147483647 seconds as zero")),
            ttl => Ok(Self { ttl, ..self }),
        }
    }

    pub(crate) fn with_values(&self, values: BTreeSet<RData>) -> Self { Self { values, ..self.clone() } }

    pub(crate) fn is_part_of(&self, whole: &Self) -> bool { self.ttl == whole.ttl && self.proxied == whole.proxied && self.values.is_subset(&whole.values) }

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

pub(crate) fn absolute(name: &str) -> Result<Name, DnsError> { resolved(name, &Name::root(), TextForm::Zone) }

fn resolved(text: &str, origin: &Name, form: TextForm) -> Result<Name, DnsError> { form.parse_name(text).and_then(|read| within(read, origin)) }

fn rooted(name: Name) -> Result<Name, DnsError> { within(name, &Name::root()) }

fn within(name: Name, origin: &Name) -> Result<Name, DnsError> {
    let absolute = if name.is_fqdn() { Ok(name) } else { name.append_domain(origin) };
    absolute.map(|held| held.to_lowercase()).map_err(DnsError::protocol("make a DNS name absolute"))
}

#[cfg(any(feature = "azure", feature = "digitalocean"))]
pub(crate) fn relative(name: &Name, apex: &Name) -> Result<String, DnsError> {
    match name.iter().len().saturating_sub(apex.iter().len()) {
        0 => Ok("@".to_owned()),
        prefix => name.iter().take(prefix).try_fold(Name::new(), Name::append_label).map(|name| TextForm::Bare.name(&name)).map_err(DnsError::protocol("form a record name relative to its zone")),
    }
}

// --- [RECORD_TYPES]

pub(crate) const fn is_supported(kind: RecordType) -> bool {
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

fn record_type(text: &str) -> Result<RecordType, DnsError> {
    let text = text.to_ascii_uppercase();
    let assigned = || match text.as_str() {
        "LOC" => Some(29),
        "IPSECKEY" => Some(45),
        "SPF" => Some(99),
        "URI" => Some(256),
        text => text.strip_prefix("TYPE")?.parse::<u16>().ok(),
    };
    text.parse::<RecordType>().or_else(|unknown| assigned().map(RecordType::from).ok_or(unknown)).map_err(DnsError::protocol("read the record type"))
}

// --- [VALUES]

pub(crate) fn absolute_data(value: RData) -> Result<RData, DnsError> {
    match value {
        RData::CNAME(CNAME(target)) => rooted(target).map(|target| RData::CNAME(CNAME(target))),
        RData::NS(NS(target)) => rooted(target).map(|target| RData::NS(NS(target))),
        RData::PTR(PTR(target)) => rooted(target).map(|target| RData::PTR(PTR(target))),
        RData::MX(value) => rooted(value.exchange).map(|exchange| RData::MX(MX::new(value.preference, exchange))),
        RData::SRV(value) => rooted(value.target).map(|target| RData::SRV(SRV::new(value.priority, value.weight, value.port, target))),
        RData::SVCB(value) => binding(value).map(RData::SVCB),
        RData::HTTPS(HTTPS(value)) => binding(value).map(|value| RData::HTTPS(HTTPS(value))),
        RData::CAA(mut value) => {
            value.tag.make_ascii_lowercase();
            Ok(RData::CAA(value))
        }
        value => Ok(value),
    }
}

fn binding(value: SVCB) -> Result<SVCB, DnsError> {
    let named = |key: SvcParamKey| match SvcParamKey::from(u16::from(key)) {
        SvcParamKey::Unknown(code) => SvcParamKey::Key(code),
        key => key,
    };
    let parameters = value.svc_params.into_iter().map(|(key, parameter)| match parameter {
        SvcParamValue::Mandatory(Mandatory(keys)) => (named(key), SvcParamValue::Mandatory(Mandatory(keys.into_iter().map(named).sorted_unstable().collect()))),
        parameter => (named(key), parameter),
    });
    let parameters = parameters.sorted_by_key(|(key, _)| *key).collect();
    rooted(value.target_name).map(|target| SVCB::new(value.svc_priority, target, parameters))
}

fn storable(key: &RecordKey, value: RData) -> Result<RData, DnsError> {
    let read = parse_value(key, &presentation(&value, TextForm::Zone), TextForm::Zone)?;
    (read == value).ok_or_else(|| DnsError::refused(key, "the text of a value reads as another value"))?;
    Ok(value)
}
