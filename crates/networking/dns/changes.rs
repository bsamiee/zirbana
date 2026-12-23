use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::RecordType;
use itertools::{EitherOrBoth, Itertools};
use serde::{Deserialize, Serialize};
use zirbana_accounts::Progress;

use crate::errors::DnsError;
use crate::records::{RecordKey, RecordSet, Ttl, supported};
use crate::zones::{Zone, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordChange {
    Create(RecordSet),
    Update { previous: RecordSet, desired: RecordSet },
    Delete(RecordSet),
}

impl RecordChange {
    pub(crate) fn between(before: Option<RecordSet>, after: Option<&RecordSet>) -> Option<Self> {
        match (before, after) {
            (None, Some(desired)) => Some(Self::Create(desired.clone())),
            (Some(previous), Some(desired)) if previous != *desired => Some(Self::Update { previous, desired: desired.clone() }),
            (Some(previous), None) => Some(Self::Delete(previous)),
            _ => None,
        }
    }

    #[must_use]
    pub const fn key(&self) -> &RecordKey {
        match self {
            Self::Create(set) | Self::Delete(set) | Self::Update { previous: set, .. } => set.key(),
        }
    }

    pub(crate) const fn desired(&self) -> Option<&RecordSet> {
        match self {
            Self::Create(set) | Self::Update { desired: set, .. } => Some(set),
            Self::Delete(_) => None,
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
    AzureDns { resource: String, etag: Option<String> },
    Cloudflare(String),
    Digitalocean(i64),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Capabilities {
    pub concurrency: Concurrency,
    pub proxies: bool,
    pub marks_records: bool,
    pub unsupported: &'static [RecordType],
}

impl Capabilities {
    pub(crate) const fn is_atomic(self) -> bool { matches!(self.concurrency, Concurrency::ConditionalBatch | Concurrency::ConditionalRecordSet) }

    pub(crate) const fn accepts(self, ttl: Ttl) -> bool {
        match ttl {
            Ttl::Automatic => self.proxies,
            Ttl::Seconds(1) => !self.proxies,
            Ttl::Seconds(_) => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(crate) struct ObservedRecord {
    pub key: RecordKey,
    pub value: Option<RecordSet>,
    pub owner: Option<String>,
    pub revision: Option<String>,
}

pub(crate) struct ProviderRecord<T> {
    pub observed: ObservedRecord,
    pub native: T,
}

pub(crate) trait RecordProvider {
    type Native;
    const CAPABILITIES: Capabilities;

    async fn list(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ProviderRecord<Self::Native>>, DnsError>;
    async fn change(&self, changes: &[RecordChange], held: Vec<ProviderRecord<Self::Native>>, owner: &str) -> Result<Vec<ChangeId>, DnsError>;

    async fn status(&self, _: &ChangeId) -> Result<Progress, DnsError> { Ok(Progress::Finished) }

    async fn observe(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> { self.list(keys).await.map(|held| observations(&held)) }

    async fn apply(&self, plan: &RecordPlan) -> Result<Vec<ChangeId>, DnsError> {
        let held = self.list(&plan.keys).await?;
        unchanged(&plan.expected, &held)?;
        match plan.changes.as_slice() {
            [] => Ok(Vec::new()),
            changes => self.change(changes, held, &plan.owner).await,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RecordPlan {
    pub(crate) zone: Zone,
    pub(crate) concurrency: Concurrency,
    pub(crate) owner: String,
    pub(crate) keys: BTreeSet<RecordKey>,
    pub(crate) expected: Vec<ObservedRecord>,
    pub(crate) changes: Vec<RecordChange>,
}

impl RecordPlan {
    #[must_use]
    pub const fn zone(&self) -> &Zone { &self.zone }
    #[must_use]
    pub const fn concurrency(&self) -> Concurrency { self.concurrency }
    #[must_use]
    pub fn changes(&self) -> &[RecordChange] { &self.changes }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

impl ZoneClient {
    pub async fn plan(&self, owner: &str, previous: &[RecordSet], desired: &[RecordSet], resumed: bool) -> Result<RecordPlan, DnsError> {
        let capabilities = self.records.capabilities();
        let apex = self.zone().apex()?;
        let previous = index(previous)?;
        let desired = index(desired)?;
        let keys: BTreeSet<_> = previous.keys().chain(desired.keys()).cloned().collect();
        keys.iter().try_for_each(|key| {
            apex.zone_of(&key.name).ok_or_else(|| DnsError::OutsideZone(key.clone()))?;
            (supported(key.kind) && !capabilities.unsupported.contains(&key.kind)).ok_or_else(|| DnsError::Unsupported(key.clone()))
        })?;
        desired.values().try_for_each(|set| {
            let key = set.key();
            let shadowed = key.kind == RecordType::CNAME && (key.name == apex && !capabilities.proxies || desired.keys().any(|other| other.name == key.name && other.kind != key.kind));
            (!shadowed && capabilities.accepts(set.ttl()) && (capabilities.proxies || !set.is_proxied())).ok_or_else(|| DnsError::Unsupported(key.clone()))
        })?;
        let expected = self.records.observe(&keys).await?;
        let by_name = expected.iter().into_group_map_by(|record| &record.key.name);
        let changes = keys
            .iter()
            .map(|key| {
                let conflict = || DnsError::Conflict(key.clone());
                let at_name = by_name.get(&key.name).into_iter().flatten();
                let rows = at_name.clone().filter(|record| record.key == *key);
                let observed = combine(rows.clone().map(|row| row.value.as_ref())).map_err(|()| conflict())?;
                let after = desired.get(key).copied();
                let prior = previous.get(key).copied();
                let tagged = rows.clone().all(|row| row.owner.as_deref() == Some(owner));
                let partially_applied = resumed
                    && observed.as_ref().is_some_and(|found| {
                        [prior, after].into_iter().flatten().any(|set| (set.ttl(), set.is_proxied()) == (found.ttl(), found.is_proxied()))
                            && found.values().iter().all(|value| [prior, after].into_iter().flatten().any(|set| set.values().contains(value)))
                            && !capabilities.is_atomic()
                            && (!capabilities.marks_records || tagged || prior.is_some_and(|set| found.values().is_subset(set.values())))
                    });
                let managed = observed.is_none() || observed.as_ref() == prior || observed.as_ref() == after && (resumed || tagged) || partially_applied;
                let unobstructed = at_name
                    .filter(|record| record.key != *key)
                    .filter(|record| record.key.kind == RecordType::CNAME || key.kind == RecordType::CNAME)
                    .filter(|record| !(capabilities.proxies && key.name == apex && matches!(record.key.kind, RecordType::NS | RecordType::SOA)))
                    .all(|record| previous.contains_key(&record.key) && !desired.contains_key(&record.key));
                (managed && (after.is_none() || unobstructed) && rows.clone().all(|row| row.owner.as_deref().is_none_or(|found| found == owner)))
                    .then(|| RecordChange::between(observed, after))
                    .ok_or_else(conflict)
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;
        Ok(RecordPlan { zone: self.zone().clone(), concurrency: capabilities.concurrency, owner: owner.to_owned(), keys, expected, changes })
    }

    pub async fn apply(&self, plan: &RecordPlan) -> Result<Vec<ChangeId>, DnsError> {
        self.zone().is_same(&plan.zone).ok_or_else(|| DnsError::ZoneChanged(plan.zone.domain.clone()))?;
        self.records.apply(plan).await
    }

    pub async fn status(&self, change: &ChangeId) -> Result<Progress, DnsError> { self.records.status(change).await }
}

fn index(sets: &[RecordSet]) -> Result<BTreeMap<RecordKey, &RecordSet>, DnsError> {
    sets.iter()
        .map(|set| (set.key().clone(), set))
        .into_group_map()
        .into_iter()
        .map(|(key, sets)| match sets.as_slice() {
            [set] => Ok((key, *set)),
            _ => Err(DnsError::Duplicate(key)),
        })
        .collect()
}

pub(crate) fn combine<'record>(mut values: impl Iterator<Item = Option<&'record RecordSet>>) -> Result<Option<RecordSet>, ()> {
    let Some(first) = values.next() else { return Ok(None) };
    let first = first.ok_or(())?;
    let values = values.try_fold(first.values().clone(), |mut combined, set| {
        let set = set.filter(|set| first.key().kind != RecordType::CNAME && set.ttl() == first.ttl() && set.is_proxied() == first.is_proxied()).ok_or(())?;
        combined.is_disjoint(set.values()).then_some(()).ok_or(())?;
        combined.extend(set.values().clone());
        Ok::<_, ()>(combined)
    })?;
    Ok(Some(first.with_values(values)))
}

// --- [PROVIDER_RECORDS]

pub(crate) fn relevant(key: &RecordKey, requested: &BTreeSet<RecordKey>) -> bool {
    requested.contains(key) || requested.iter().any(|change| key.name == change.name && (change.kind == RecordType::CNAME || key.kind == RecordType::CNAME))
}

pub(crate) fn observations<T>(held: &[ProviderRecord<T>]) -> Vec<ObservedRecord> { held.iter().map(|row| row.observed.clone()).sorted_unstable().collect() }

#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
pub(crate) fn record_changes<T>(changes: &[RecordChange], held: Vec<ProviderRecord<T>>) -> (Vec<ProviderRecord<T>>, Vec<(&RecordSet, &hickory_resolver::proto::rr::RData)>) {
    let desired = changes.iter().map(|change| (change.key(), change.desired())).collect::<BTreeMap<_, _>>();
    let (remove, keep): (Vec<_>, Vec<_>) = held.into_iter().filter_map(|row| desired.get(&row.observed.key).map(|want| (row, *want))).partition(|(row, want)| {
        !want.zip(row.observed.value.as_ref()).is_some_and(|(want, found)| (want.ttl(), want.is_proxied()) == (found.ttl(), found.is_proxied()) && found.values().is_subset(want.values()))
    });
    let retained: BTreeSet<_> = keep.iter().filter_map(|(row, _)| row.observed.value.as_ref()).flat_map(|set| set.values().iter().map(move |data| (set.key(), data))).collect();
    let added = desired.values().copied().flatten().flat_map(|set| set.values().iter().map(move |data| (set, data))).filter(|(set, data)| !retained.contains(&(set.key(), *data))).collect();
    (remove.into_iter().map(|(row, _)| row).collect(), added)
}

pub(crate) fn unchanged<T>(expected: &[ObservedRecord], held: &[ProviderRecord<T>]) -> Result<(), DnsError> {
    let observed = observations(held);
    expected
        .iter()
        .merge_join_by(&observed, Ord::cmp)
        .find_map(|pair| match pair {
            EitherOrBoth::Both(..) => None,
            EitherOrBoth::Left(record) | EitherOrBoth::Right(record) => Some(DnsError::Stale(record.key.clone())),
        })
        .map_or(Ok(()), Err)
}

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
pub(crate) async fn sequence<T, Changes: IntoIterator<Item = ChangeId>>(
    operations: impl IntoIterator<Item = T>,
    apply: impl AsyncFn(T) -> Result<Changes, DnsError>,
) -> Result<Vec<ChangeId>, DnsError> {
    use futures::{TryStreamExt, stream};

    stream::iter(operations.into_iter().map(Ok))
        .try_fold(Vec::new(), async |mut completed, operation| match apply(operation).await {
            Ok(changes) => {
                completed.extend(changes);
                Ok(completed)
            }
            Err(source) if completed.is_empty() => Err(source),
            Err(source) => Err(DnsError::Partial { completed, source: Box::new(source) }),
        })
        .await
}

#[cfg(any(feature = "cloudflare", feature = "google"))]
pub(crate) fn remote_key(name: &str, kind: &str) -> Result<RecordKey, DnsError> {
    let name = crate::records::absolute(name).map(|name| name.to_lowercase()).map_err(DnsError::protocol("decode a provider record name"))?;
    Ok(RecordKey { name, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) })
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) fn exact_rows<T>(
    rows: impl IntoIterator<Item = T>,
    keys: &BTreeSet<RecordKey>,
    identity: impl Fn(&T) -> Result<RecordKey, DnsError>,
    fields: impl Fn(&T, &RecordKey) -> Result<(Option<RecordSet>, Option<String>, Option<String>), DnsError>,
) -> Result<Vec<ProviderRecord<T>>, DnsError> {
    rows.into_iter()
        .filter_map(|native| {
            let key = match identity(&native) {
                Ok(key) => key,
                Err(source) => return Some(Err(source)),
            };
            relevant(&key, keys).then(|| {
                let (value, owner, revision) = fields(&native, &key)?;
                Ok(ProviderRecord { observed: ObservedRecord { key, value, owner, revision }, native })
            })
        })
        .collect()
}

#[cfg(any(feature = "aws", feature = "google"))]
pub(crate) fn keep_native<T>(changes: &[RecordChange], held: Vec<ProviderRecord<T>>) -> impl Iterator<Item = T> {
    let keys = changes.iter().map(RecordChange::key).collect::<BTreeSet<_>>();
    held.into_iter().filter(move |row| keys.contains(&row.observed.key)).map(|row| row.native)
}
