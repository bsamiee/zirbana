use core::{fmt, iter, net::IpAddr, num::NonZero, str::FromStr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::rdata::HTTPS;
use hickory_resolver::proto::rr::rdata::svcb::{Mandatory, SvcParamValue};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinEncodable, BinEncoder};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use self::presentation::{PresentationFormat, from_wire};
use crate::errors::DnsError;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod presentation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TTL]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ttl {
    Automatic,
    Seconds(u32),
}

impl Ttl {
    pub(crate) const fn seconds(self) -> Option<u32> {
        match self {
            Self::Automatic => None,
            Self::Seconds(seconds) => Some(seconds),
        }
    }

    const fn served(self) -> u32 {
        match self {
            Self::Automatic => 300,
            Self::Seconds(seconds) => seconds,
        }
    }

    #[must_use]
    pub const fn lifetime(self) -> Duration { Duration::from_secs(1).saturating_mul(self.served()) }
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
    pub(crate) fn related(&self) -> impl Iterator<Item = Self> {
        let kinds = [RecordType::A, RecordType::AAAA, RecordType::CNAME];
        let beside = kinds.contains(&self.kind).then_some(kinds).into_iter().flatten();
        iter::once(self.kind).chain(beside).map(|kind| Self { name: self.name.clone(), kind })
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
    pub(crate) fn from_provider(apex: &Name, name: &str, kind: &str, form: PresentationFormat) -> Result<Self, DnsError> {
        let name = if name == "@" { apex.clone() } else { form.parse_name(name, apex)? };
        Ok(Self { name, kind: record_type(kind).unwrap_or(RecordType::ZERO) })
    }
}

impl fmt::Display for RecordKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = PresentationFormat::ZONE.name(&self.name);
        if let RecordType::Unknown(number) = self.kind { write!(f, "{name} TYPE{number}") } else { write!(f, "{name} {}", self.kind) }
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
    proxied: bool,
    values: BTreeSet<RData>,
}

impl RecordSet {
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
        let values = values.map(|value| if value.record_type() == kind { canonical(&key, value) } else { Err(conflict()) }).collect::<Result<BTreeSet<_>, _>>()?;
        (kind != RecordType::CNAME || values.len() == 1).ok_or_else(conflict)?;
        Self { key, ttl: Ttl::Automatic, proxied: false, values }.with_ttl(ttl)
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn from_provider(key: &RecordKey, ttl: Option<impl TryInto<u32>>, values: impl IntoIterator<Item = Result<RData, DnsError>>) -> Result<Self, DnsError> {
        let ttl = ttl.and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| DnsError::refused(key, "the provider states no TTL for it"))?;
        Self::new(key.name.clone(), Ttl::Seconds(ttl), values.into_iter().collect::<Result<Vec<_>, _>>()?)
    }

    #[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
    pub(crate) fn seconds(&self) -> Result<u32, DnsError> { self.ttl.seconds().ok_or_else(|| DnsError::refused(&self.key, "the provider needs its TTL in seconds")) }

    pub fn proxied(self) -> Result<Self, DnsError> {
        match self.key.kind {
            RecordType::A | RecordType::AAAA | RecordType::CNAME => Ok(Self { ttl: Ttl::Automatic, proxied: true, ..self }),
            _ => Err(DnsError::refused(&self.key, "a proxy stands behind addresses and aliases alone")),
        }
    }

    pub fn with_ttl(self, ttl: Ttl) -> Result<Self, DnsError> {
        match ttl {
            Ttl::Seconds(seconds) if seconds > i32::MAX.cast_unsigned() => Err(DnsError::refused(&self.key, "resolvers read a TTL above 2147483647 seconds as zero")),
            Ttl::Seconds(_) if self.proxied => Err(DnsError::refused(&self.key, "the provider chooses the TTL of a proxied record set")),
            _ => Ok(Self { ttl, ..self }),
        }
    }

    pub(crate) fn unified<'set>(parts: impl IntoIterator<Item = &'set Self>) -> Option<Self> {
        let join = |merged: Self, next: Self| {
            let values = merged.values.into_iter().chain(next.values).collect();
            Self { key: merged.key, ttl: merged.ttl.min(next.ttl), proxied: merged.proxied || next.proxied, values }
        };
        parts.into_iter().map(Self::with_explicit_ttl).reduce(join)
    }

    pub(crate) fn with_explicit_ttl(&self) -> Self { Self { ttl: if self.proxied { Ttl::Automatic } else { Ttl::Seconds(self.ttl.served()) }, ..self.clone() } }

    pub(crate) fn with_values(&self, values: BTreeSet<RData>) -> Option<Self> { (!values.is_empty()).then(|| Self { key: self.key.clone(), ttl: self.ttl, proxied: self.proxied, values }) }

    pub fn is_part_of<'set>(&self, sets: impl IntoIterator<Item = &'set Self>) -> bool { sets.into_iter().any(|set| self.matches_properties(set) && self.values.is_subset(&set.values)) }

    fn matches_properties(&self, other: &Self) -> bool { (&self.key, self.ttl, self.proxied) == (&other.key, other.ttl, other.proxied) }

    #[must_use]
    pub const fn key(&self) -> &RecordKey { &self.key }
    #[must_use]
    pub const fn ttl(&self) -> Ttl { self.ttl }
    #[must_use]
    pub const fn is_proxied(&self) -> bool { self.proxied }
    #[must_use]
    pub const fn values(&self) -> &BTreeSet<RData> { &self.values }

    pub fn zone_values(&self) -> impl Iterator<Item = String> { self.values.iter().map(|value| PresentationFormat::ZONE.write(value)) }

    pub fn by_value<'set>(sets: impl IntoIterator<Item = &'set Self>) -> BTreeMap<String, Settings> {
        sets.into_iter().flat_map(|set| set.zone_values().map(|value| (value, Settings { ttl: set.ttl.seconds(), proxied: set.proxied }))).collect()
    }
}

impl fmt::Display for RecordSet {
    fn fmt(&self, text: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(text, "{}", self.zone_values().format(", "))?;
        self.ttl.seconds().iter().try_for_each(|ttl| write!(text, " (TTL {ttl})"))?;
        text.write_str(if self.proxied { " behind the proxy" } else { "" })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub ttl: Option<u32>,
    pub proxied: bool,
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
        Self { name: PresentationFormat::ZONE.name(&set.key.name), kind: set.key.kind.to_string(), ttl: set.ttl.seconds(), proxied: set.proxied, values: set.zone_values().collect() }
    }
}

impl TryFrom<RecordSetFields> for RecordSet {
    type Error = DnsError;

    fn try_from(RecordSetFields { name, kind, ttl, proxied, values }: RecordSetFields) -> Result<Self, DnsError> {
        let ttl = ttl.map_or(Ttl::Automatic, Ttl::Seconds);
        let set = Self::parse(&name, &kind, ttl, values.iter().map(String::as_str))?;
        if proxied { set.proxied()?.with_ttl(ttl) } else { Ok(set) }
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordChange {
    pub key: RecordKey,
    pub previous: Vec<RecordSet>,
    pub desired: Option<RecordSet>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn merge_record_sets<'set>(parts: impl IntoIterator<Item = &'set RecordSet>) -> Vec<RecordSet> {
    let join = |merged: Vec<&'set RecordSet>, next: Vec<&'set RecordSet>| {
        let is_apart = merged.iter().cartesian_product(&next).all(|(part, other)| part.matches_properties(other) && part.values.is_disjoint(&other.values));
        if is_apart { Ok([merged, next].concat()) } else { Err((merged, next)) }
    };
    let groups = parts.into_iter().sorted().map(|part| vec![part]).coalesce(join);
    groups.filter_map(|group| group.first()?.with_values(group.iter().flat_map(|part| &part.values).cloned().collect())).collect()
}

fn record_type(text: &str) -> Result<RecordType, DnsError> {
    const ADDITIONAL_TYPES: [(&str, u16); 4] = [("IPSECKEY", 45), ("LOC", 29), ("SPF", 99), ("URI", 256)];
    let text = text.to_ascii_uppercase();
    let number = ADDITIONAL_TYPES.iter().find(|(name, _)| *name == text).map(|(_, number)| *number).or_else(|| text.strip_prefix("TYPE")?.parse().ok());
    number.map_or_else(|| text.parse().map_err(DnsError::protocol("read the record type")), |number| Ok(RecordType::from(number)))
}

#[cfg(any(feature = "azure", feature = "digitalocean"))]
pub(crate) fn relative_name(name: &Name, apex: &Name) -> String {
    let [name, apex] = [name, apex].map(|name| PresentationFormat::ZONE.name(name));
    name.strip_suffix(&apex).and_then(|prefix| prefix.strip_suffix('.')).unwrap_or("@").to_owned()
}

pub(crate) fn canonical(key: &RecordKey, mut value: RData) -> Result<RData, DnsError> {
    match &mut value {
        RData::A(_)
        | RData::AAAA(_)
        | RData::CNAME(_)
        | RData::MX(_)
        | RData::NAPTR(_)
        | RData::NS(_)
        | RData::PTR(_)
        | RData::SRV(_)
        | RData::SSHFP(_)
        | RData::TLSA(_)
        | RData::Unknown { code: RecordType::DS, .. } => (),
        RData::CAA(issuer) => issuer.tag.make_ascii_lowercase(),
        RData::HTTPS(HTTPS(binding)) | RData::SVCB(binding) => {
            binding.target_name = binding.target_name.to_lowercase();
            binding.svc_params.sort_by_key(|(parameter, _)| *parameter);
            let mandatory = binding.svc_params.iter_mut().filter_map(|(_, parameter)| if let SvcParamValue::Mandatory(Mandatory(keys)) = parameter { Some(keys) } else { None });
            mandatory.for_each(|keys| keys.sort_unstable());
        }
        RData::TXT(text) if !text.txt_data.is_empty() => (),
        _ => return Err(DnsError::refused(key, "record sets hold no value of its type, or it is empty")),
    }
    let mut octets = Vec::new();
    let mut encoder = BinEncoder::new(&mut octets);
    encoder.set_canonical_form(true);
    value.emit(&mut encoder).map_err(DnsError::protocol(format_args!("encode {key}")))?;
    from_wire(value.record_type(), &octets)
}
