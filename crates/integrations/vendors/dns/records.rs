use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::rdata::{CAA, CNAME, HTTPS, MX, NS, PTR, SRV, SVCB, TXT};
pub use hickory_resolver::proto::rr::{Name, RData, RecordType};
use hickory_resolver::proto::serialize::binary::{BinDecoder, Restrict};
use itertools::{EitherOrBoth, Itertools};
use serde::{Deserialize, Serialize};
use zirbana_document::dns::Zone;

use crate::account::Accounts;
use crate::dns::{Authority, BoundZone, Observation, absolute};
use crate::error::VendorsError;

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
        let records = Self::new(key.name.clone(), ttl, values).and_then(|set| if proxied { set.proxied() } else { Ok(set) }).map_err(serde::de::Error::custom)?;
        (records.key == key && records.ttl == ttl).then_some(records).ok_or_else(|| serde::de::Error::custom("record type or TTL disagrees with its values"))
    }
}

impl RecordSet {
    pub fn addresses(name: Name, ttl: Ttl, addresses: impl IntoIterator<Item = core::net::IpAddr>) -> Result<Vec<Self>, VendorsError> {
        let by_family = addresses.into_iter().map(RData::from).into_group_map_by(RData::record_type);
        by_family.into_iter().sorted_unstable_by_key(|(kind, _)| *kind).map(move |(_, records)| Self::new(name.clone(), ttl, records)).collect()
    }

    pub fn new(name: Name, ttl: Ttl, values: impl IntoIterator<Item = RData>) -> Result<Self, VendorsError> {
        let name = name.append_domain(&Name::root()).map(|name| name.to_lowercase()).map_err(|source| failed("make the record name absolute", source))?;
        let values = values.into_iter().map(absolute_data).collect::<Result<BTreeSet<_>, _>>()?;
        let kind = values.first().ok_or_else(|| VendorsError::Empty(name.clone()))?.record_type();
        let key = RecordKey { name, kind };
        values.iter().all(|value| value.record_type() == kind).then_some(()).ok_or_else(|| VendorsError::Mixed(key.clone()))?;
        match kind {
            RecordType::CNAME if values.len() != 1 => Err(VendorsError::Mixed(key.clone())),
            RecordType::TXT if values.iter().any(|value| matches!(value, RData::TXT(chars) if chars.txt_data.is_empty())) => Err(VendorsError::UnsupportedRecord(key.clone())),
            kind if supported(kind) => Ok(()),
            _ => Err(VendorsError::UnsupportedRecord(key.clone())),
        }?;
        Ok(Self { key, ttl, proxied: false, values })
    }

    pub fn proxied(self) -> Result<Self, VendorsError> {
        match self.key.kind {
            RecordType::A | RecordType::AAAA | RecordType::CNAME => Ok(Self { ttl: Ttl::Automatic, proxied: true, ..self }),
            _ => Err(VendorsError::UnsupportedRecord(self.key)),
        }
    }

    #[must_use]
    pub const fn key(&self) -> &RecordKey { &self.key }
    #[must_use]
    pub const fn ttl(&self) -> Ttl { self.ttl }
    #[must_use]
    pub const fn is_proxied(&self) -> bool { self.proxied }
    #[must_use]
    pub const fn values(&self) -> &BTreeSet<RData> { &self.values }
}

pub(super) fn absolute_data(value: RData) -> Result<RData, VendorsError> {
    let root = |name: Name| name.append_domain(&Name::root()).map(|name| name.to_lowercase()).map_err(|error| failed("make the record target absolute", error));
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

// --- [CHANGES] -------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

    #[must_use]
    pub const fn key(&self) -> &RecordKey {
        match self {
            Self::Create(set) | Self::Retire(set) | Self::Replace { previous: set, .. } => set.key(),
        }
    }

    pub(super) const fn desired(&self) -> Option<&RecordSet> {
        match self {
            Self::Create(set) | Self::Replace { desired: set, .. } => Some(set),
            Self::Retire(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

impl BoundZone {
    pub async fn status(&self, change: &ChangeId) -> Result<ChangeStatus, VendorsError> {
        match (change, self.target.as_ref()) {
            (ChangeId::Route53(id), Some(super::Target::Aws(target))) => target.status(id).await,
            (ChangeId::CloudDns(id), Some(super::Target::Google(target))) => target.status(id).await,
            (ChangeId::Azure { .. }, Some(super::Target::Azure(_)))
            | (ChangeId::Cloudflare(_), Some(super::Target::Cloudflare(_)))
            | (ChangeId::Digitalocean(_), Some(super::Target::Digitalocean(_))) => Ok(ChangeStatus::Committed),
            _ => Err(VendorsError::AuthorityChanged),
        }
    }
}

// --- [PLANNING] ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

#[derive(Debug, Serialize, Deserialize)]
pub struct Plan {
    observation: Observation,
    concurrency: Concurrency,
    zone: Zone,
    owner: String,
    keys: BTreeSet<RecordKey>,
    basis: Vec<Entry>,
    edits: Vec<Edit>,
}

impl Plan {
    #[must_use]
    pub const fn observation(&self) -> &Observation { &self.observation }
    #[must_use]
    pub const fn concurrency(&self) -> Concurrency { self.concurrency }
    #[must_use]
    pub fn edits(&self) -> &[Edit] { &self.edits }

    pub async fn apply(&self, accounts: &Accounts) -> Result<Receipt, VendorsError> { BoundZone::connect(&self.zone, accounts).await?.apply(self).await }
}

pub async fn plan(zone: &Zone, accounts: &Accounts, owner: &str, previous: &[RecordSet], desired: &[RecordSet]) -> Result<Plan, VendorsError> {
    BoundZone::connect(zone, accounts).await?.diff(owner, previous, desired, false).await
}

pub async fn resume(zone: &Zone, accounts: &Accounts, owner: &str, previous: &[RecordSet], desired: &[RecordSet]) -> Result<Plan, VendorsError> {
    BoundZone::connect(zone, accounts).await?.diff(owner, previous, desired, true).await
}

pub async fn challenge(zone: &Zone, accounts: &Accounts, owner: &str, proof: &RecordSet, action: Challenge) -> Result<Plan, VendorsError> {
    BoundZone::connect(zone, accounts).await?.challenge(owner, proof, action).await
}

impl BoundZone {
    pub async fn apply(&self, plan: &Plan) -> Result<Receipt, VendorsError> {
        self.observation.same_authority(&plan.observation).then_some(()).ok_or(VendorsError::AuthorityChanged)?;
        self.target.as_ref().ok_or(VendorsError::External)?.apply(&plan.keys, &plan.basis, &plan.edits, &plan.owner).await
    }

    pub async fn challenge(&self, owner: &str, proof: &RecordSet, action: Challenge) -> Result<Plan, VendorsError> {
        let observation = &self.observation;
        let target = self.target.as_ref().ok_or(VendorsError::External)?;
        let key = proof.key();
        let apex = absolute(&observation.domain).map_err(|source| failed("read the zone name", source))?;
        apex.zone_of(&key.name).then_some(()).ok_or_else(|| VendorsError::OutsideZone(key.clone()))?;
        (key.kind == RecordType::TXT
            && (match (proof.ttl, &observation.authority) {
                (Ttl::Seconds(1), Authority::Cloudflare { .. }) => false,
                (Ttl::Automatic, authority) => matches!(authority, Authority::Cloudflare { .. }),
                (Ttl::Seconds(_), _) => true,
            }))
        .then_some(())
        .ok_or_else(|| VendorsError::UnsupportedRecord(key.clone()))?;
        let keys = BTreeSet::from([key.clone()]);
        let basis = target.inspect(&keys).await?;
        let rows = basis.iter().filter(|entry| &entry.key == key);
        let before = combine(rows.clone().map(|row| row.value.as_ref())).map_err(|()| VendorsError::Conflict(key.clone()))?;
        let overlaps = rows.filter(|row| row.value.as_ref().is_some_and(|set| !set.values.is_disjoint(&proof.values)));
        let conflicting = basis.iter().any(|row| row.key.kind == RecordType::CNAME)
            || match action {
                Challenge::Publish => overlaps.clone().any(|row| row.owner.as_deref() != Some(owner)),
                Challenge::Resume | Challenge::Withdraw => overlaps.clone().any(|row| matches!(&observation.authority, Authority::Cloudflare { .. }) && row.owner.as_deref() != Some(owner)),
            };
        (!conflicting).then_some(()).ok_or_else(|| VendorsError::Conflict(key.clone()))?;
        let values = before.as_ref().map(|set| &set.values);
        let next = match action {
            Challenge::Publish | Challenge::Resume => Some(values.map_or_else(|| proof.values.clone(), |values| values | &proof.values)),
            Challenge::Withdraw => values.map(|values| values - &proof.values),
        }
        .filter(|values| !values.is_empty());
        let after = next.map(|replacement| RecordSet { values: replacement, ..before.as_ref().unwrap_or(proof).clone() });
        let edits = Edit::between(before, after.as_ref()).into_iter().collect();
        Ok(Plan { observation: observation.clone(), concurrency: target.concurrency(), zone: self.zone.clone(), owner: owner.to_owned(), keys, basis, edits })
    }

    pub async fn diff(&self, owner: &str, previous: &[RecordSet], desired: &[RecordSet], dispatched: bool) -> Result<Plan, VendorsError> {
        let observation = &self.observation;
        let target = self.target.as_ref().ok_or(VendorsError::External)?;
        let apex = absolute(&observation.domain).map_err(|source| failed("read the zone name", source))?;
        let previous = index(previous)?;
        let desired = index(desired)?;
        let keys: BTreeSet<_> = previous.keys().chain(desired.keys()).cloned().collect();
        keys.iter().try_for_each(|key| {
            apex.zone_of(&key.name).then_some(()).ok_or_else(|| VendorsError::OutsideZone(key.clone()))?;
            supports(&observation.authority, key.kind).then_some(()).ok_or_else(|| VendorsError::UnsupportedRecord(key.clone()))
        })?;
        let cloudflare = matches!(&observation.authority, Authority::Cloudflare { .. });
        desired.values().try_for_each(|set| {
            let incompatible = set.key.kind == RecordType::CNAME && (set.key.name == apex && !cloudflare || desired.keys().any(|key| key.name == set.key.name && key.kind != set.key.kind));
            let unavailable = match (cloudflare, set.ttl) {
                (true, Ttl::Seconds(1)) | (false, Ttl::Automatic) => true,
                _ => !cloudflare && set.proxied,
            };
            (!incompatible && !unavailable).then_some(()).ok_or_else(|| VendorsError::UnsupportedRecord(set.key.clone()))
        })?;
        let basis = target.inspect(&keys).await?;
        let by_name = basis.iter().into_group_map_by(|entry| &entry.key.name);
        let edits = keys
            .iter()
            .map(|key| {
                let conflict = || VendorsError::Conflict(key.clone());
                let at_name = by_name.get(&key.name).into_iter().flatten();
                let rows = at_name.clone().filter(|entry| entry.key == *key);
                let observed = combine(rows.clone().map(|row| row.value.as_ref())).map_err(|()| conflict())?;
                let after = desired.get(key).copied();
                let prior = previous.get(key).copied();
                let tagged = rows.clone().all(|row| row.owner.as_deref() == Some(owner));
                let partially_applied = dispatched
                    && observed.as_ref().is_some_and(|found| {
                        [prior, after].into_iter().flatten().any(|set| (set.ttl, set.proxied) == (found.ttl, found.proxied))
                            && found.values.iter().all(|value| [prior, after].into_iter().flatten().any(|set| set.values.contains(value)))
                            && match observation.authority {
                                Authority::Cloudflare { .. } => tagged || prior.is_some_and(|set| found.values.is_subset(&set.values)),
                                Authority::Digitalocean => true,
                                _ => false,
                            }
                    });
                let managed = observed.is_none() || observed.as_ref() == prior || observed.as_ref() == after && (dispatched || tagged) || partially_applied;
                let unobstructed = at_name
                    .filter(|entry| entry.key != *key)
                    .filter(|entry| entry.key.kind == RecordType::CNAME || key.kind == RecordType::CNAME)
                    .filter(|entry| !(cloudflare && key.name == apex && matches!(entry.key.kind, RecordType::NS | RecordType::SOA)))
                    .all(|entry| previous.contains_key(&entry.key) && !desired.contains_key(&entry.key));
                (managed && (after.is_none() || unobstructed) && rows.clone().all(|row| row.owner.as_deref().is_none_or(|found| found == owner)))
                    .then(|| Edit::between(observed, after))
                    .ok_or_else(conflict)
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;
        Ok(Plan { observation: observation.clone(), concurrency: target.concurrency(), zone: self.zone.clone(), owner: owner.to_owned(), keys, basis, edits })
    }
}

fn index(sets: &[RecordSet]) -> Result<BTreeMap<RecordKey, &RecordSet>, VendorsError> {
    sets.iter()
        .map(|set| (set.key.clone(), set))
        .into_group_map()
        .into_iter()
        .map(|(key, sets)| match sets.as_slice() {
            [set] => Ok((key, *set)),
            _ => Err(VendorsError::Duplicate(key)),
        })
        .collect()
}

fn combine<'record>(mut values: impl Iterator<Item = Option<&'record RecordSet>>) -> Result<Option<RecordSet>, ()> {
    let Some(first) = values.next() else { return Ok(None) };
    let first = first.ok_or(())?;
    let values = values.try_fold(first.values.clone(), |mut combined, set| {
        let set = set.filter(|set| first.key.kind != RecordType::CNAME && set.ttl == first.ttl && set.proxied == first.proxied).ok_or(())?;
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

pub(super) fn unchanged<T>(basis: &[Entry], live: &[Live<T>]) -> Result<(), VendorsError> {
    let observed = observations(live);
    basis
        .iter()
        .merge_join_by(&observed, Ord::cmp)
        .find_map(|pair| match pair {
            EitherOrBoth::Both(..) => None,
            EitherOrBoth::Left(entry) | EitherOrBoth::Right(entry) => Some(VendorsError::Stale(entry.key.clone())),
        })
        .map_or(Ok(()), Err)
}

pub(super) async fn sequence<T, Changes: IntoIterator<Item = ChangeId>>(
    operations: impl IntoIterator<Item = T>,
    apply: impl AsyncFn(T) -> Result<Changes, VendorsError>,
) -> Result<Vec<ChangeId>, VendorsError> {
    use futures::{TryStreamExt, stream};

    stream::iter(operations.into_iter().map(Ok))
        .try_fold(Vec::new(), async |mut completed, operation| match apply(operation).await {
            Ok(changes) => {
                completed.extend(changes);
                Ok(completed)
            }
            Err(source) if completed.is_empty() => Err(source),
            Err(source) => Err(VendorsError::Partial { completed, source: Box::new(source) }),
        })
        .await
}

// --- [WIRE] ----------------------------------------------------------------------------

pub(crate) fn failed(operation: &'static str, source: impl Into<Box<dyn core::error::Error + Send + Sync>>) -> VendorsError { VendorsError::Provider { operation, source: source.into() } }

pub(super) const fn supported(kind: RecordType) -> bool {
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

const fn supports(authority: &Authority, kind: RecordType) -> bool {
    supported(kind)
        && match authority {
            Authority::External => false,
            Authority::Cloudflare { .. } | Authority::Azure { .. } => !matches!(kind, RecordType::HTTPS | RecordType::SVCB),
            Authority::Digitalocean => !matches!(kind, RecordType::HTTPS | RecordType::PTR | RecordType::SVCB),
            Authority::Aws { .. } | Authority::Google { .. } => true,
        }
}

pub(super) fn remote_key(name: &str, kind: &str) -> Result<RecordKey, VendorsError> {
    let name = absolute(name).map(|name| name.to_lowercase()).map_err(|source| failed("decode a provider record name", source))?;
    Ok(RecordKey { name, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) })
}

pub(super) fn exact_rows<T>(
    rows: impl IntoIterator<Item = T>,
    keys: &BTreeSet<RecordKey>,
    identity: impl Fn(&T) -> Result<RecordKey, VendorsError>,
    fields: impl Fn(&T, &RecordKey) -> Result<(Option<RecordSet>, Option<String>, Option<String>), VendorsError>,
) -> Result<Vec<Live<T>>, VendorsError> {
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
    pub(super) fn seconds(self, key: &RecordKey) -> Result<u32, VendorsError> {
        match self {
            Self::Seconds(seconds) => Ok(seconds),
            Self::Automatic => Err(VendorsError::UnsupportedRecord(key.clone())),
        }
    }
}

pub(super) fn parse_value(key: &RecordKey, value: &str, bare_txt: bool) -> Result<RData, VendorsError> {
    match key.kind {
        RecordType::A => value.parse::<core::net::Ipv4Addr>().map(RData::from).map_err(|source| failed("decode an A record", source)),
        RecordType::AAAA => value.parse::<core::net::Ipv6Addr>().map(RData::from).map_err(|source| failed("decode an AAAA record", source)),
        RecordType::CNAME => absolute(value).map(|target| RData::CNAME(CNAME(target.to_lowercase()))).map_err(|source| failed("decode a CNAME record", source)),
        RecordType::TXT if bare_txt && !value.starts_with('"') => TXT::try_from(value.to_owned()).map(RData::TXT).map_err(|source| failed("decode a TXT record", source)),
        RecordType::TXT => txt(value).map(RData::TXT),
        RecordType::CAA => parse_caa(value),
        kind if supported(kind) => RData::try_from_str(kind, value).map_err(|source| failed("decode DNS record data", source)).and_then(absolute_data),
        _ => Err(VendorsError::UnsupportedRecord(key.clone())),
    }
}

fn txt(value: &str) -> Result<TXT, VendorsError> {
    let mut bytes = value.bytes().peekable();
    let skip = || failed("decode DNS TXT presentation", "invalid character-string or numeric escape");
    let parts = core::iter::from_fn(|| {
        while bytes.next_if(u8::is_ascii_whitespace).is_some() {}
        bytes.peek()?;
        let quoted = bytes.next_if_eq(&b'"').is_some();
        let part = core::iter::from_fn(|| match bytes.peek().copied() {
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
                        .ok_or_else(skip),
                    Some(byte) => Ok(byte),
                    None => Err(skip()),
                })
            }
            Some(_) => bytes.next().map(Ok),
            None if quoted => Some(Err(skip())),
            None => None,
        })
        .collect::<Result<Vec<_>, _>>();
        Some(part.and_then(|part| bytes.peek().is_none_or(u8::is_ascii_whitespace).then_some(part).ok_or_else(skip)))
    })
    .collect::<Result<Vec<_>, _>>()?;
    TXT::try_new(parts.into_iter()).map_err(|source| failed("decode DNS TXT presentation", source))
}

fn parse_caa(value: &str) -> Result<RData, VendorsError> {
    let invalid = || failed("decode CAA presentation", "expected flags, tag and a character string");
    let (flags, record) = value.trim_start().split_once(char::is_whitespace).ok_or_else(invalid)?;
    let (tag, record) = record.trim_start().split_once(char::is_whitespace).ok_or_else(invalid)?;
    let flags = flags.parse::<u8>().map_err(|error| failed("decode CAA flags", error))?;
    let text_record = txt(record.trim_start())?;
    let [chunk] = text_record.txt_data.as_ref() else { return Err(invalid()) };
    caa_bytes(flags, tag, chunk)
}

pub(super) fn caa(flags: u8, tag: &str, value: &str) -> Result<RData, VendorsError> { caa_bytes(flags, tag, value.as_bytes()) }

fn caa_bytes(flags: u8, tag: &str, value: &[u8]) -> Result<RData, VendorsError> {
    let size = u8::try_from(tag.len()).map_err(|error| failed("encode the CAA tag", error))?;
    let data = [flags, size].into_iter().chain(tag.bytes()).chain(value.iter().copied()).collect::<Vec<_>>();
    let length = u16::try_from(data.len()).map_err(|error| failed("represent the CAA record length", error))?;
    RData::read(&mut BinDecoder::new(&data), RecordType::CAA, Restrict::new(length)).map_err(|error| failed("decode the CAA record", error))
}

pub(super) fn caa_text(value: &CAA) -> Result<(u8, &str, &str), VendorsError> {
    let flags = value.flags();
    core::str::from_utf8(&value.value).map(|text| (flags, value.tag.as_str(), text)).map_err(|error| failed("encode the CAA record value", error))
}

pub(super) fn read_set<'record>(key: &RecordKey, ttl: Ttl, proxied: bool, values: impl IntoIterator<Item = &'record str>, bare_txt: bool) -> Result<RecordSet, VendorsError> {
    let values = values.into_iter().map(|value| parse_value(key, value, bare_txt)).collect::<Result<Vec<_>, _>>()?;
    let result = RecordSet::new(key.name.clone(), ttl, values)?;
    if proxied { result.proxied() } else { Ok(result) }
}

pub(super) fn presentation(value: &RData) -> String {
    let quoted = |bytes: &[u8]| {
        let text = bytes
            .iter()
            .map(|&byte| match byte {
                b'"' | b'\\' => format!("\\{}", char::from(byte)),
                b' '..=b'~' => char::from(byte).to_string(),
                _ => format!("\\{byte:03}"),
            })
            .collect::<String>();
        format!("\"{text}\"")
    };
    match value {
        RData::TXT(txt) => txt.txt_data.iter().map(|part| quoted(part)).join(" "),
        RData::CAA(value) => format!("{} {} {}", value.flags(), value.tag, quoted(&value.value)),
        _ => value.to_string(),
    }
}

pub(super) fn exact_set<'record>(key: &RecordKey, simple: bool, ttl: Option<u32>, data: impl IntoIterator<Item = &'record str>) -> Result<Option<RecordSet>, VendorsError> {
    (simple && supported(key.kind))
        .then(|| {
            let ttl = ttl.ok_or_else(|| VendorsError::Missing(key.clone()))?;
            read_set(key, Ttl::Seconds(ttl), false, data, false)
        })
        .transpose()
}
