use core::{fmt, net::IpAddr, num::NonZero, str::FromStr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::rdata::HTTPS;
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use self::presentation::PresentationFormat;
use crate::errors::DnsError;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod presentation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TTL]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ttl {
    Automatic,
    Proxied,
    Seconds(u32),
}

impl Ttl {
    const UNSTATED: u32 = 300;

    pub const fn seconds(self) -> Option<u32> { if let Self::Seconds(seconds) = self { Some(seconds) } else { None } }

    pub fn lifetime(self) -> Duration { Duration::from_secs(self.seconds().unwrap_or(Self::UNSTATED).into()) }
}

impl From<Option<NonZero<u32>>> for Ttl {
    fn from(seconds: Option<NonZero<u32>>) -> Self { seconds.map_or(Self::Automatic, |seconds| Self::Seconds(seconds.get())) }
}

// --- [RECORD_KEYS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr)]
pub struct RecordKey {
    pub name: Name,
    pub kind: RecordType,
}

impl RecordKey {
    pub(crate) fn concerns(&self, other: &Self) -> bool {
        let kinds = [self.kind, other.kind];
        self.name == other.name && (self.kind == other.kind || kinds.contains(&RecordType::CNAME) || kinds.into_iter().all(RecordType::is_ip_addr))
    }

    pub(crate) fn from_provider(apex: &Name, name: &str, kind: &str, form: PresentationFormat) -> Result<Self, DnsError> {
        let name = if name == "@" { apex.clone() } else { form.parse_name(name, apex)? };
        Ok(Self { name, kind: record_type(kind).unwrap_or(RecordType::ZERO) })
    }
}

impl fmt::Display for RecordKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = PresentationFormat::ZONE.name(&self.name);
        match self.kind {
            RecordType::ZERO => write!(f, "{name}"),
            RecordType::Unknown(number) => write!(f, "{name} TYPE{number}"),
            kind => write!(f, "{name} {kind}"),
        }
    }
}

impl FromStr for RecordKey {
    type Err = DnsError;

    fn from_str(text: &str) -> Result<Self, DnsError> {
        let (name, kind) = text.rsplit_once(' ').ok_or_else(|| DnsError::refused(text, "a record key has a name and a type"))?;
        Ok(Self { name: PresentationFormat::ZONE.absolute(name)?, kind: record_type(kind)? })
    }
}

// --- [RECORD_SETS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(try_from = "RecordSetFields", into = "RecordSetFields")]
#[schemars(with = "RecordSetFields")]
pub struct RecordSet {
    key: RecordKey,
    ttl: Ttl,
    values: BTreeSet<RData>,
}

impl RecordSet {
    // --- [CONSTRUCTION]

    pub fn addresses(name: &str, ttl: Ttl, addresses: impl IntoIterator<Item = IpAddr>) -> Result<Vec<Self>, DnsError> {
        let host = PresentationFormat::ZONE.absolute(name)?;
        let by_family = addresses.into_iter().map(RData::from).into_group_map_by(RData::record_type);
        by_family.into_iter().sorted_unstable_by_key(|(kind, _)| *kind).map(|(_, records)| Self::new(host.clone(), ttl, records)).collect()
    }

    pub fn parse<'text>(name: &str, kind: &str, ttl: Ttl, values: impl IntoIterator<Item = &'text str>) -> Result<Self, DnsError> {
        let key = format!("{name} {kind}").parse::<RecordKey>()?;
        let values = values.into_iter().map(|value| PresentationFormat::ZONE.parse(&key, value)).collect::<Result<Vec<_>, _>>()?;
        Self::new(key.name, ttl, values)
    }

    pub fn new(name: Name, ttl: Ttl, values: impl IntoIterator<Item = RData>) -> Result<Self, DnsError> {
        let name = name.append_domain(&Name::root()).map_err(DnsError::protocol("make a DNS name absolute"))?.to_lowercase();
        let mut values = values.into_iter().peekable();
        let kind = values.peek().ok_or_else(|| DnsError::refused(PresentationFormat::ZONE.name(&name), "a record set needs a value"))?.record_type();
        let key = RecordKey { name, kind };
        let conflict = || DnsError::refused(&key, "its values conflict");
        let values = values.map(|value| if value.record_type() == kind { canonical(&key.name, value) } else { Err(conflict()) }).collect::<Result<BTreeSet<_>, _>>()?;
        (kind != RecordType::CNAME || values.len() == 1).ok_or_else(conflict)?;
        Self { key, ttl: Ttl::Automatic, values }.with_ttl(ttl)
    }

    pub(crate) fn from_provider(key: &RecordKey, ttl: Option<u32>, values: impl IntoIterator<Item = Result<RData, DnsError>>) -> Result<Self, DnsError> {
        let ttl = ttl.ok_or_else(|| DnsError::refused(key, "the provider states no TTL for it"))?;
        Self::new(key.name.clone(), Ttl::Seconds(ttl), values.into_iter().collect::<Result<Vec<_>, _>>()?)
    }

    pub(crate) fn seconds(&self) -> Result<u32, DnsError> { self.ttl.seconds().ok_or_else(|| DnsError::refused(&self.key, "the provider needs its TTL in seconds")) }

    pub fn with_ttl(self, ttl: Ttl) -> Result<Self, DnsError> {
        match ttl {
            Ttl::Seconds(seconds) if seconds > i32::MAX.cast_unsigned() => Err(DnsError::refused(&self.key, "resolvers read a TTL above 2147483647 seconds as zero")),
            Ttl::Proxied if !(self.key.kind.is_ip_addr() || self.key.kind == RecordType::CNAME) => Err(DnsError::refused(&self.key, "a proxy stands behind addresses and aliases alone")),
            ttl => Ok(Self { ttl, ..self }),
        }
    }

    pub(crate) fn with_explicit_ttl(&self) -> Self { Self { ttl: if self.ttl == Ttl::Automatic { Ttl::Seconds(Ttl::UNSTATED) } else { self.ttl }, ..self.clone() } }

    pub(crate) fn with_values(&self, values: BTreeSet<RData>) -> Option<Self> { (!values.is_empty()).then(|| Self { key: self.key.clone(), ttl: self.ttl, values }) }

    // --- [COMBINATION]

    pub(crate) fn separated(&self) -> impl Iterator<Item = Self> { self.values.iter().filter_map(|value| self.with_values(BTreeSet::from([value.clone()]))) }

    pub(crate) fn unified<'set>(parts: impl IntoIterator<Item = &'set Self>) -> Option<Self> {
        let join = |merged: Self, next: Self| Self { key: merged.key, ttl: merged.ttl.min(next.ttl), values: merged.values.into_iter().chain(next.values).collect() };
        parts.into_iter().map(Self::with_explicit_ttl).reduce(join)
    }

    pub(crate) fn by_ttl<'set>(parts: impl IntoIterator<Item = &'set Self>) -> Vec<Self> {
        let parts = parts.into_iter().sorted_by_key(|part| part.ttl).collect_vec();
        let equal = parts.chunk_by(|one, other| one.ttl == other.ttl);
        equal.filter_map(|equal| equal.first()?.with_values(equal.iter().flat_map(|part| &part.values).cloned().collect())).collect()
    }

    // --- [QUESTIONS]

    pub(crate) fn is_part_of<'set>(&self, sets: impl IntoIterator<Item = &'set Self>) -> bool {
        sets.into_iter().any(|set| (&self.key, self.ttl) == (&set.key, set.ttl) && self.values.is_subset(&set.values))
    }

    pub const fn key(&self) -> &RecordKey { &self.key }
    pub const fn ttl(&self) -> Ttl { self.ttl }
    pub const fn is_proxied(&self) -> bool { matches!(self.ttl, Ttl::Proxied) }
    pub const fn values(&self) -> &BTreeSet<RData> { &self.values }
    pub(crate) fn rows(&self) -> impl Iterator<Item = (Ttl, &RData)> { self.values.iter().map(|value| (self.ttl, value)) }

    pub fn ips(&self) -> impl Iterator<Item = IpAddr> { self.values.iter().filter_map(RData::ip_addr) }

    pub fn zone_values(&self) -> impl Iterator<Item = String> { self.values.iter().map(|value| PresentationFormat::ZONE.write(value)) }

    pub fn by_value<'set>(sets: impl IntoIterator<Item = &'set Self>) -> BTreeMap<String, Ttl> { sets.into_iter().flat_map(|set| set.zone_values().map(|value| (value, set.ttl))).collect() }
}

impl fmt::Display for RecordSet {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(text, "{}", self.zone_values().format(", "))?;
        match self.ttl {
            Ttl::Automatic => Ok(()),
            Ttl::Proxied => text.write_str(" behind the proxy"),
            Ttl::Seconds(seconds) => write!(text, " (TTL {seconds})"),
        }
    }
}

#[derive(Serialize, Deserialize, schemars::JsonSchema)]
struct RecordSetFields {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ttl: Option<u32>,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    proxied: bool,
    values: Vec<String>,
}

impl From<RecordSet> for RecordSetFields {
    fn from(set: RecordSet) -> Self {
        Self { name: PresentationFormat::ZONE.name(&set.key.name), kind: set.key.kind.to_string(), ttl: set.ttl.seconds(), proxied: set.is_proxied(), values: set.zone_values().collect() }
    }
}

impl TryFrom<RecordSetFields> for RecordSet {
    type Error = DnsError;

    fn try_from(RecordSetFields { name, kind, ttl, proxied, values }: RecordSetFields) -> Result<Self, DnsError> {
        let ttl = match ttl {
            Some(_) if proxied => return Err(DnsError::refused(format_args!("{name} {kind}"), "the provider chooses the TTL of a proxied record set")),
            Some(seconds) => Ttl::Seconds(seconds),
            None if proxied => Ttl::Proxied,
            None => Ttl::Automatic,
        };
        Self::parse(&name, &kind, ttl, values.iter().map(String::as_str))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn record_type(text: &str) -> Result<RecordType, DnsError> {
    const ADDITIONAL_TYPES: [(&str, u16); 4] = [("IPSECKEY", 45), ("LOC", 29), ("SPF", 99), ("URI", 256)];
    let text = text.to_ascii_uppercase();
    let number = ADDITIONAL_TYPES.iter().find(|(name, _)| *name == text).map(|(_, number)| *number).or_else(|| text.strip_prefix("TYPE")?.parse().ok());
    number.map_or_else(|| text.parse().map_err(DnsError::protocol("read the record type")), |number| Ok(RecordType::from(number)))
}

pub(crate) fn relative_name(name: &Name, apex: &Name) -> String {
    let [name, apex] = [name, apex].map(|name| PresentationFormat::ZONE.name(name));
    name.strip_suffix(&apex).and_then(|prefix| prefix.strip_suffix('.')).unwrap_or("@").to_owned()
}

pub(crate) fn canonical(name: &Name, mut value: RData) -> Result<RData, DnsError> {
    if let RData::SVCB(binding) | RData::HTTPS(HTTPS(binding)) = &mut value {
        binding.svc_params.sort_by_key(|(parameter, _)| *parameter);
    }
    let key = RecordKey { name: name.clone(), kind: value.record_type() };
    let text = PresentationFormat::ZONE.text(&value).map_err(DnsError::protocol(format_args!("encode {key}")))?;
    PresentationFormat::ZONE.parse(&key, &text)
}
