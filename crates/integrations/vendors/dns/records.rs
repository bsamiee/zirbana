use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::rdata::{CNAME, TXT};
pub use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{EitherOrBoth, Itertools};
use serde::{Deserialize, Serialize};
use zirbana_document::dns::Zone;
use zirbana_document::identity::ZoneId;

use crate::account::Accounts;
use crate::dns::{Authority, BoundZone, Observation, absolute};

// --- [RECORDS] -------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Ttl {
    Automatic,
    Seconds(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RecordKey {
    pub name: Name,
    pub kind: RecordType,
}

impl core::fmt::Display for RecordKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "{} {}", self.name, self.kind) }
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
        let records = Self::new(key.name.clone(), ttl, values)
            .and_then(|set| match proxied {
                true => set.proxied(),
                false => Ok(set),
            })
            .map_err(serde::de::Error::custom)?;
        (records.key == key && records.ttl == ttl).then_some(records).ok_or_else(|| serde::de::Error::custom("record type or TTL disagrees with its values"))
    }
}

impl RecordSet {
    pub fn addresses(name: Name, ttl: Ttl, addresses: impl IntoIterator<Item = std::net::IpAddr>) -> Result<Vec<Self>, RecordError> {
        let by_family = addresses.into_iter().map(RData::from).into_group_map_by(RData::record_type);
        by_family.into_iter().sorted_unstable_by_key(|(kind, _)| *kind).map(|(_, addresses)| Self::new(name.clone(), ttl, addresses)).collect()
    }

    pub fn new(name: Name, ttl: Ttl, values: impl IntoIterator<Item = RData>) -> Result<Self, RecordError> {
        let name = name.append_domain(&Name::root()).map_err(|source| failed("make the record name absolute", source))?;
        let values = values
            .into_iter()
            .map(|value| match value {
                RData::CNAME(target) => target.0.append_domain(&Name::root()).map(|name| RData::CNAME(CNAME(name))).map_err(|source| failed("make the CNAME target absolute", source)),
                value => Ok(value),
            })
            .collect::<Result<BTreeSet<_>, _>>()?;
        let kind = values.first().ok_or_else(|| RecordError::Empty(name.clone()))?.record_type();
        let key = RecordKey { name, kind };
        values.iter().all(|value| value.record_type() == kind).then_some(()).ok_or_else(|| RecordError::Mixed(key.clone()))?;
        match kind {
            RecordType::CNAME if values.len() != 1 => Err(RecordError::Mixed(key.clone())),
            RecordType::A | RecordType::AAAA | RecordType::CNAME => Ok(()),
            RecordType::TXT if values.iter().all(|value| matches!(value, RData::TXT(chars) if !chars.txt_data.is_empty())) => Ok(()),
            _ => Err(RecordError::UnsupportedRecord(key.clone())),
        }?;
        Ok(Self { key, ttl, proxied: false, values })
    }

    pub fn proxied(self) -> Result<Self, RecordError> {
        match self.key.kind {
            RecordType::A | RecordType::AAAA | RecordType::CNAME => Ok(Self { proxied: true, ttl: Ttl::Automatic, ..self }),
            _ => Err(RecordError::UnsupportedRecord(self.key)),
        }
    }

    pub fn key(&self) -> &RecordKey { &self.key }
    pub fn ttl(&self) -> Ttl { self.ttl }
    pub fn is_proxied(&self) -> bool { self.proxied }
    pub fn values(&self) -> &BTreeSet<RData> { &self.values }
}

// --- [CHANGES] -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Edit {
    Create(RecordSet),
    Replace { previous: RecordSet, desired: RecordSet },
    Retire(RecordSet),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Challenge {
    Publish,
    Resume,
    Withdraw,
}

impl Edit {
    fn between(before: Option<RecordSet>, after: Option<&RecordSet>) -> Option<Self> {
        match (before, after) {
            (None, Some(desired)) => Some(Self::Create(desired.clone())),
            (Some(previous), Some(desired)) if previous != *desired => Some(Self::Replace { previous, desired: desired.clone() }),
            (Some(previous), None) => Some(Self::Retire(previous)),
            _ => None,
        }
    }

    pub fn key(&self) -> &RecordKey {
        match self {
            Self::Create(set) | Self::Retire(set) | Self::Replace { previous: set, .. } => set.key(),
        }
    }

    pub(super) fn desired(&self) -> Option<&RecordSet> {
        match self {
            Self::Create(set) | Self::Replace { desired: set, .. } => Some(set),
            Self::Retire(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Concurrency {
    ConditionalBatch,
    ConditionalRecordSet,
    ReadBeforeBatch,
    ReadBeforeRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeId {
    Route53(String),
    CloudDns(String),
    Azure { resource: String, etag: Option<String> },
    Cloudflare(String),
    Digitalocean(i64),
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub changes: Vec<ChangeId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ChangeStatus {
    Pending,
    Committed,
    Serving,
    Unknown,
}

impl BoundZone<'_> {
    pub async fn status(&self, change: &ChangeId) -> Result<ChangeStatus, RecordError> {
        match (change, self.target.as_ref()) {
            (ChangeId::Route53(id), Some(super::Target::Aws(target))) => target.status(id).await,
            (ChangeId::CloudDns(id), Some(super::Target::Google(target))) => target.status(id).await,
            (ChangeId::Azure { .. }, Some(super::Target::Azure(_))) | (ChangeId::Cloudflare(_), Some(super::Target::Cloudflare(_))) | (ChangeId::Digitalocean(_), Some(super::Target::Digitalocean(_))) =>
                Ok(ChangeStatus::Committed),
            _ => Err(RecordError::AuthorityChanged),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error(transparent)]
    Lookup(#[from] super::LookupError),
    #[error(transparent)]
    Vendor(#[from] crate::error::VendorsError),
    #[error("could not {operation}: {source}")]
    Provider { operation: &'static str, source: Box<dyn core::error::Error + Send + Sync> },
    #[error("the record set above {0} is empty")]
    Empty(Name),
    #[error("record set {0} has conflicting values")]
    Mixed(RecordKey),
    #[error("record set {0} occurs more than once")]
    Duplicate(RecordKey),
    #[error("DNS reconciliation does not support record set {0}")]
    UnsupportedRecord(RecordKey),
    #[error("record set {0} is outside the selected zone")]
    OutsideZone(RecordKey),
    #[error("external DNS is managed outside the engine")]
    External,
    #[error("DNS zone {0} is already present in the selected account")]
    OccupiedZone(ZoneId),
    #[error("DNS zone {0} has more than one matching public authority")]
    AmbiguousZone(ZoneId),
    #[error("DNS zone {0} is absent from the selected account")]
    MissingZone(ZoneId),
    #[error("DNS zone {0} needs an explicit provider account for creation")]
    MissingZoneAccount(ZoneId),
    #[error("record set {0} conflicts with independent DNS ownership or has drifted")]
    Conflict(RecordKey),
    #[error("the selected DNS authority changed after planning")]
    AuthorityChanged,
    #[error("record set {0} changed after planning")]
    Stale(RecordKey),
    #[error("record set {0} is missing provider identity or data")]
    Missing(RecordKey),
    #[error("the provider finished {count} DNS operations before an error: {source}", count = completed.len())]
    Partial { completed: Vec<ChangeId>, source: Box<Self> },
}

// --- [PLANNING] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Entry {
    pub key: RecordKey,
    pub value: Option<RecordSet>,
    pub owner: Option<String>,
    pub revision: Option<String>,
}

pub(super) struct Live<T> {
    pub entry: Entry,
    pub native: T,
}

#[derive(Debug, Serialize)]
pub struct Plan {
    observation: Observation,
    concurrency: Concurrency,
    #[serde(skip)]
    zone: Option<Zone>,
    #[serde(skip)]
    owner: String,
    #[serde(skip)]
    keys: BTreeSet<RecordKey>,
    #[serde(skip)]
    basis: Vec<Entry>,
    edits: Vec<Edit>,
}

impl Plan {
    pub fn observation(&self) -> &Observation { &self.observation }
    pub fn concurrency(&self) -> Concurrency { self.concurrency }
    pub fn edits(&self) -> &[Edit] { &self.edits }

    pub async fn apply(&self, accounts: &Accounts<'_>) -> Result<Receipt, RecordError> {
        let zone = self.zone.as_ref().ok_or(RecordError::AuthorityChanged)?;
        BoundZone::connect(zone, accounts).await?.apply(self).await
    }
}

pub async fn plan(zone: &Zone, accounts: &Accounts<'_>, owner: &str, previous: &[RecordSet], desired: &[RecordSet]) -> Result<Plan, RecordError> {
    BoundZone::connect(zone, accounts).await?.diff(owner, previous, desired, false).await.map(|plan| Plan { zone: Some(zone.clone()), ..plan })
}

pub async fn resume(zone: &Zone, accounts: &Accounts<'_>, owner: &str, previous: &[RecordSet], desired: &[RecordSet]) -> Result<Plan, RecordError> {
    BoundZone::connect(zone, accounts).await?.diff(owner, previous, desired, true).await.map(|plan| Plan { zone: Some(zone.clone()), ..plan })
}

pub async fn challenge(zone: &Zone, accounts: &Accounts<'_>, owner: &str, proof: &RecordSet, action: Challenge) -> Result<Plan, RecordError> {
    BoundZone::connect(zone, accounts).await?.challenge(owner, proof, action).await.map(|plan| Plan { zone: Some(zone.clone()), ..plan })
}

impl BoundZone<'_> {
    pub async fn apply(&self, plan: &Plan) -> Result<Receipt, RecordError> {
        self.observation.same_authority(&plan.observation).then_some(()).ok_or(RecordError::AuthorityChanged)?;
        self.target.as_ref().ok_or(RecordError::External)?.apply(&plan.keys, &plan.basis, &plan.edits, &plan.owner).await
    }

    pub async fn challenge(&self, owner: &str, proof: &RecordSet, action: Challenge) -> Result<Plan, RecordError> {
        let observation = &self.observation;
        let target = self.target.as_ref().ok_or(RecordError::External)?;
        let key = proof.key();
        let apex = absolute(&observation.domain).map_err(|source| failed("read the zone name", source))?;
        apex.zone_of(&key.name).then_some(()).ok_or_else(|| RecordError::OutsideZone(key.clone()))?;
        (key.kind == RecordType::TXT && (proof.ttl != Ttl::Automatic || matches!(&observation.authority, Authority::Cloudflare { .. })))
            .then_some(())
            .ok_or_else(|| RecordError::UnsupportedRecord(key.clone()))?;
        let keys = BTreeSet::from([key.clone()]);
        let basis = target.inspect(&keys).await?;
        let rows = basis.iter().filter(|entry| &entry.key == key);
        let before = combine(rows.clone().map(|row| row.value.as_ref())).map_err(|()| RecordError::Conflict(key.clone()))?;
        let overlaps = rows.filter(|row| row.value.as_ref().is_some_and(|set| !set.values.is_disjoint(&proof.values)));
        let conflicting = basis.iter().any(|row| row.key.kind == RecordType::CNAME)
            || match action {
                Challenge::Publish => overlaps.clone().any(|row| row.owner.as_deref() != Some(owner)),
                Challenge::Resume | Challenge::Withdraw => overlaps.clone().any(|row| matches!(&observation.authority, Authority::Cloudflare { .. }) && row.owner.as_deref() != Some(owner)),
            };
        (!conflicting).then_some(()).ok_or_else(|| RecordError::Conflict(key.clone()))?;
        let values = before.as_ref().map(|set| &set.values);
        let next = match action {
            Challenge::Publish | Challenge::Resume => Some(values.map_or_else(|| proof.values.clone(), |values| values | &proof.values)),
            Challenge::Withdraw => values.map(|values| values - &proof.values),
        }
        .filter(|values| !values.is_empty());
        let after = next.map(|values| RecordSet { values, ..before.as_ref().unwrap_or(proof).clone() });
        let edits = Edit::between(before, after.as_ref()).into_iter().collect();
        Ok(Plan { zone: None, owner: owner.to_owned(), observation: observation.clone(), concurrency: target.concurrency(), basis, keys, edits })
    }

    pub async fn diff(&self, owner: &str, previous: &[RecordSet], desired: &[RecordSet], dispatched: bool) -> Result<Plan, RecordError> {
        let observation = &self.observation;
        let target = self.target.as_ref().ok_or(RecordError::External)?;
        let apex = absolute(&observation.domain).map_err(|source| failed("read the zone name", source))?;
        let previous = index(previous)?;
        let desired = index(desired)?;
        let keys: BTreeSet<_> = previous.keys().chain(desired.keys()).cloned().collect();
        keys.iter().try_for_each(|key| apex.zone_of(&key.name).then_some(()).ok_or_else(|| RecordError::OutsideZone(key.clone())))?;
        let cloudflare = matches!(&observation.authority, Authority::Cloudflare { .. });
        desired.values().try_for_each(|set| {
            let incompatible = set.key.kind == RecordType::CNAME && (set.key.name == apex && !cloudflare || desired.keys().any(|key| key.name == set.key.name && key.kind != set.key.kind));
            let unavailable = !cloudflare && (set.proxied || set.ttl == Ttl::Automatic);
            (!incompatible && !unavailable).then_some(()).ok_or_else(|| RecordError::UnsupportedRecord(set.key.clone()))
        })?;
        let basis = target.inspect(&keys).await?;
        let by_name = basis.iter().into_group_map_by(|entry| &entry.key.name);
        let edits = keys
            .iter()
            .map(|key| {
                let conflict = || RecordError::Conflict(key.clone());
                let at_name = by_name.get(&key.name).into_iter().flatten();
                let rows = at_name.clone().filter(|entry| entry.key == *key);
                let observed = combine(rows.clone().map(|row| row.value.as_ref())).map_err(|()| conflict())?;
                let after = desired.get(key).copied();
                let prior = previous.get(key).copied();
                let tagged = rows.clone().all(|row| row.owner.as_deref() == Some(owner));
                let partially_applied = dispatched && observed.as_ref().is_some_and(|found| {
                    matches!(observation.authority, Authority::Cloudflare { .. } | Authority::Digitalocean)
                        && [prior, after].into_iter().flatten().any(|set| (set.ttl, set.proxied) == (found.ttl, found.proxied))
                        && found.values.iter().all(|value| {
                            [prior, after].into_iter().flatten().any(|set| set.values.contains(value))
                        })
                        && (cloudflare && tagged || prior.is_some_and(|set| found.values.is_subset(&set.values)))
                });
                let owned = observed.is_none()
                    || observed.as_ref() == prior
                    || observed.as_ref() == after && (dispatched || tagged)
                    || partially_applied;
                let unobstructed = at_name
                    .filter(|entry| entry.key != *key)
                    .filter(|entry| entry.key.kind == RecordType::CNAME || key.kind == RecordType::CNAME)
                    .filter(|entry| !(cloudflare && key.name == apex && matches!(entry.key.kind, RecordType::NS | RecordType::SOA)))
                    .all(|entry| previous.contains_key(&entry.key) && !desired.contains_key(&entry.key));
                (owned && (after.is_none() || unobstructed) && rows.clone().all(|row| row.owner.as_deref().is_none_or(|found| found == owner))).then(|| Edit::between(observed, after)).ok_or_else(conflict)
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;
        Ok(Plan { zone: None, owner: owner.to_owned(), observation: observation.clone(), concurrency: target.concurrency(), basis, keys, edits })
    }
}

fn index(sets: &[RecordSet]) -> Result<BTreeMap<RecordKey, &RecordSet>, RecordError> {
    sets.iter()
        .map(|set| (set.key.clone(), set))
        .into_group_map()
        .into_iter()
        .map(|(key, sets)| match sets.as_slice() {
            [set] => Ok((key, *set)),
            _ => Err(RecordError::Duplicate(key)),
        })
        .collect()
}

fn combine<'a>(mut values: impl Iterator<Item = Option<&'a RecordSet>>) -> Result<Option<RecordSet>, ()> {
    let Some(first) = values.next() else { return Ok(None) };
    let first = first.ok_or(())?;
    let values = values.try_fold(first.values.clone(), |mut combined, set| {
        let set = set.filter(|set| set.ttl == first.ttl && set.proxied == first.proxied).ok_or(())?;
        combined.is_disjoint(&set.values).then_some(()).ok_or(())?;
        combined.extend(set.values.clone());
        Ok::<_, ()>(combined)
    })?;
    Ok(Some(RecordSet { values, ..first.clone() }))
}

pub(super) fn relevant(key: &RecordKey, requested: &BTreeSet<RecordKey>) -> bool {
    requested.contains(key) || requested.iter().any(|edit| key.name == edit.name && (edit.kind == RecordType::CNAME || key.kind == RecordType::CNAME))
}

pub(super) fn observations<T>(live: &[Live<T>]) -> Vec<Entry> { live.iter().map(|row| row.entry.clone()).sorted_unstable().collect() }

pub(super) fn record_changes<T>(edits: &[Edit], live: Vec<Live<T>>) -> (Vec<Live<T>>, Vec<(&RecordSet, &RData)>) {
    let desired = edits.iter().map(|edit| (edit.key(), edit.desired())).collect::<BTreeMap<_, _>>();
    let (remove, keep): (Vec<_>, Vec<_>) = live
        .into_iter()
        .filter_map(|row| desired.get(&row.entry.key).map(|want| (row, *want)))
        .partition(|(row, want)| !want.zip(row.entry.value.as_ref()).is_some_and(|(want, found)| (want.ttl, want.proxied) == (found.ttl, found.proxied) && found.values.is_subset(&want.values)));
    let retained: BTreeSet<_> = keep.iter().filter_map(|(row, _)| row.entry.value.as_ref()).flat_map(|set| set.values.iter().map(move |data| (&set.key, data))).collect();
    let added = desired.values().copied().flatten().flat_map(|set| set.values.iter().map(move |data| (set, data))).filter(|(set, data)| !retained.contains(&(&set.key, *data))).collect();
    (remove.into_iter().map(|(row, _)| row).collect(), added)
}

pub(super) fn unchanged<T>(basis: &[Entry], live: &[Live<T>]) -> Result<(), RecordError> {
    let observed = observations(live);
    basis
        .iter()
        .merge_join_by(&observed, Ord::cmp)
        .find_map(|pair| match pair {
            EitherOrBoth::Both(..) => None,
            EitherOrBoth::Left(entry) | EitherOrBoth::Right(entry) => Some(RecordError::Stale(entry.key.clone())),
        })
        .map_or(Ok(()), Err)
}

pub(super) async fn sequence<T>(operations: impl IntoIterator<Item = T>, apply: impl AsyncFn(T) -> Result<ChangeId, RecordError>) -> Result<Vec<ChangeId>, RecordError> {
    use futures::{TryStreamExt, stream};

    stream::iter(operations.into_iter().map(Ok))
        .try_fold(Vec::new(), async |mut completed, operation| match apply(operation).await {
            Ok(id) => {
                completed.push(id);
                Ok(completed)
            }
            Err(source) if completed.is_empty() => Err(source),
            Err(source) => Err(RecordError::Partial { completed, source: Box::new(source) }),
        })
        .await
}

// --- [WIRE] ----------------------------------------------------------------------------

pub(super) fn failed(operation: &'static str, source: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> RecordError { RecordError::Provider { operation, source: source.into() } }

pub(super) fn supported(kind: RecordType) -> bool { matches!(kind, RecordType::A | RecordType::AAAA | RecordType::CNAME | RecordType::TXT) }

pub(super) fn remote_key(name: &str, kind: &str) -> Result<RecordKey, RecordError> {
    let name = absolute(name).map_err(|source| failed("decode a provider record name", source))?;
    Ok(RecordKey { name, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) })
}

pub(super) fn exact_rows<T>(
    rows: impl IntoIterator<Item = T>,
    keys: &BTreeSet<RecordKey>,
    identity: impl Fn(&T) -> Result<RecordKey, RecordError>,
    fields: impl Fn(&T, &RecordKey) -> Result<(Option<RecordSet>, Option<String>, Option<String>), RecordError>,
) -> Result<Vec<Live<T>>, RecordError> {
    rows.into_iter()
        .filter_map(|native| {
            let key = match identity(&native) {
                Ok(key) => key,
                Err(source) => return Some(Err(source)),
            };
            relevant(&key, keys).then(|| {
                let (value, owner, revision) = fields(&native, &key)?;
                Ok(Live { entry: Entry { key, value, owner, revision }, native })
            })
        })
        .collect()
}

pub(super) fn keep_native<T>(edits: &[Edit], live: Vec<Live<T>>) -> impl Iterator<Item = T> {
    let keys = edits.iter().map(Edit::key).collect::<BTreeSet<_>>();
    live.into_iter().filter(move |row| keys.contains(&row.entry.key)).map(|row| row.native)
}

impl Ttl {
    pub(super) fn seconds(self, key: &RecordKey) -> Result<u32, RecordError> {
        match self {
            Self::Seconds(seconds) => Ok(seconds),
            Self::Automatic => Err(RecordError::UnsupportedRecord(key.clone())),
        }
    }
}

pub(super) fn parse_value(key: &RecordKey, value: &str, bare_txt: bool) -> Result<RData, RecordError> {
    match key.kind {
        RecordType::A => value.parse::<std::net::Ipv4Addr>().map(RData::from).map_err(|source| failed("decode an A record", source)),
        RecordType::AAAA => value.parse::<std::net::Ipv6Addr>().map(RData::from).map_err(|source| failed("decode an AAAA record", source)),
        RecordType::CNAME => absolute(value).map(|target| RData::CNAME(CNAME(target))).map_err(|source| failed("decode a CNAME record", source)),
        RecordType::TXT if bare_txt && !value.starts_with('"') => TXT::try_from(value.to_owned()).map(RData::TXT).map_err(|source| failed("decode a TXT record", source)),
        RecordType::TXT => txt(value).map(RData::TXT),
        _ => Err(RecordError::UnsupportedRecord(key.clone())),
    }
}

fn txt(value: &str) -> Result<TXT, RecordError> {
    let mut bytes = value.bytes().peekable();
    let mut skip = || failed("decode DNS TXT presentation", "invalid character-string or numeric escape");
    let parts = std::iter::from_fn(|| {
        while bytes.next_if(u8::is_ascii_whitespace).is_some() {}
        bytes.peek()?;
        let quoted = bytes.next_if_eq(&b'"').is_some();
        let part = std::iter::from_fn(|| match bytes.peek().copied() {
            Some(b'"') if quoted => {
                bytes.next();
                None
            }
            Some(byte) if !quoted && byte.is_ascii_whitespace() => None,
            Some(b'\\') => {
                bytes.next();
                Some(match bytes.next() {
                    Some(digit) if digit.is_ascii_digit() => bytes
                        .next()
                        .zip(bytes.next())
                        .and_then(|(tens, ones)| [digit, tens, ones].into_iter().try_fold(0_u16, |number, digit| digit.is_ascii_digit().then(|| number * 10 + u16::from(digit - b'0'))))
                        .and_then(|number| u8::try_from(number).ok())
                        .ok_or_else(&mut skip),
                    Some(byte) => Ok(byte),
                    None => Err(skip()),
                })
            }
            Some(_) => bytes.next().map(Ok),
            None if quoted => Some(Err(skip())),
            None => None,
        })
        .collect::<Result<Vec<_>, _>>();
        Some(part.and_then(|part| bytes.peek().is_none_or(u8::is_ascii_whitespace).then_some(part).ok_or_else(&mut skip)))
    })
    .collect::<Result<Vec<_>, _>>()?;
    TXT::try_new(parts.into_iter()).map_err(|source| failed("decode DNS TXT presentation", source))
}

pub(super) fn read_set<'a>(key: &RecordKey, ttl: Ttl, proxied: bool, values: impl IntoIterator<Item = &'a str>, bare_txt: bool) -> Result<RecordSet, RecordError> {
    let values = values.into_iter().map(|value| parse_value(key, value, bare_txt)).collect::<Result<Vec<_>, _>>()?;
    let result = RecordSet::new(key.name.clone(), ttl, values)?;
    match proxied {
        true => result.proxied(),
        false => Ok(result),
    }
}

pub(super) fn presentation(value: &RData) -> String {
    match value {
        RData::TXT(txt) => txt
            .txt_data
            .iter()
            .map(|part| {
                format!(
                    "\"{}\"",
                    part.iter()
                        .map(|&byte| match byte {
                            b'"' | b'\\' => format!("\\{}", char::from(byte)),
                            b' '..=b'~' => char::from(byte).to_string(),
                            _ => format!("\\{byte:03}"),
                        })
                        .collect::<String>()
                )
            })
            .join(" "),
        _ => value.to_string(),
    }
}

pub(super) fn exact_set<'a>(key: &RecordKey, simple: bool, ttl: Option<u32>, data: impl IntoIterator<Item = &'a str>) -> Result<Option<RecordSet>, RecordError> {
    (simple && supported(key.kind))
        .then(|| {
            let ttl = ttl.ok_or_else(|| RecordError::Missing(key.clone()))?;
            read_set(key, Ttl::Seconds(ttl), false, data, false)
        })
        .transpose()
}
