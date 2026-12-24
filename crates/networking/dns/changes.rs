use std::collections::{BTreeMap, BTreeSet};

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use futures::future::join_all;
#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use hickory_resolver::proto::rr::Name;
use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::ProviderError;
use zirbana_accounts::{Observation, Operation};

use crate::errors::DnsError;
use crate::records::{RecordKey, RecordSet, Ttl, is_supported};
use crate::zones::{Zone, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordChange {
    Create(RecordSet),
    Update { previous: RecordSet, desired: RecordSet },
    Delete(RecordSet),
}

impl RecordChange {
    fn between(before: Option<RecordSet>, after: Option<RecordSet>) -> Option<Self> {
        match (before, after) {
            (None, Some(desired)) => Some(Self::Create(desired)),
            (Some(previous), Some(desired)) if previous != desired => Some(Self::Update { previous, desired }),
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

    #[must_use]
    pub const fn desired(&self) -> Option<&RecordSet> {
        match self {
            Self::Create(set) | Self::Update { desired: set, .. } => Some(set),
            Self::Delete(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    pub conditional: bool,
    pub proxies: bool,
    pub marks_records: bool,
    pub unsupported: &'static [RecordType],
}

impl Capabilities {
    fn accepts(self, set: &RecordSet) -> bool {
        let is_known = is_supported(set.key().kind) && !self.unsupported.contains(&set.key().kind);
        is_known
            && match set.ttl() {
                Ttl::Automatic => self.proxies,
                Ttl::Seconds(seconds) => !self.proxies || seconds != 1,
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub key: RecordKey,
    pub value: Option<RecordSet>,
    pub native: Value,
}

impl Record {
    #[must_use]
    pub fn observe(key: RecordKey, id: Option<String>, value: Option<Result<RecordSet, DnsError>>, native: Value) -> Observation<Self> {
        let id = id.unwrap_or_else(|| key.to_string());
        let (value, failure) = value.transpose().map_or_else(|error| (None, Some(error.to_string())), |value| (value, None));
        Observation { failure, ..Observation::new(id.clone(), id, None, true, Self { key, value, native }) }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordPlan {
    zone: Observation<Zone>,
    conditional: bool,
    owner: Uuid,
    keys: BTreeSet<RecordKey>,
    expected: Vec<Observation<Record>>,
    changes: Vec<RecordChange>,
}

impl RecordPlan {
    #[must_use]
    pub const fn zone(&self) -> &Observation<Zone> { &self.zone }
    #[must_use]
    pub const fn is_conditional(&self) -> bool { self.conditional }
    #[must_use]
    pub fn changes(&self) -> &[RecordChange] { &self.changes }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn plan(&self, owner: Uuid, previous: &[RecordSet], desired: &[RecordSet], resumed: bool) -> Result<RecordPlan, DnsError> {
        let capabilities = self.managed()?.capabilities();
        let apex = self.zone.observed.apex()?;
        let previous = indexed(previous)?;
        let desired = indexed(desired)?;
        let keys = previous.keys().chain(desired.keys()).copied().cloned().collect::<BTreeSet<_>>();
        keys.iter().try_for_each(|key| self.zone.observed.holding(key).map(drop))?;
        desired.iter().try_for_each(|(key, set)| {
            let is_alias = key.kind == RecordType::CNAME;
            let is_shadowed = is_alias && (key.name == apex && !capabilities.proxies || desired.keys().any(|other| other.name == key.name && other.kind != key.kind));
            (!is_shadowed && capabilities.accepts(set) && (capabilities.proxies || !set.is_proxied())).ok_or_else(|| DnsError::unsupported(key))
        })?;
        let expected = self.records(Some(&keys)).await?;
        let by_name = expected.iter().into_group_map_by(|row| &row.observed.key.name);
        let changes = keys
            .iter()
            .map(|key| {
                let at_name = by_name.get(&key.name).into_iter().flatten().copied();
                let rows = at_name.clone().filter(|row| row.observed.key == *key);
                let (prior, after) = (previous.get(key).copied(), desired.get(key).copied());
                let is_ours = |row: &Observation<Record>, found: &RecordSet| {
                    let is_marked = !capabilities.marks_records || row.is_owned_by(owner);
                    prior.is_some_and(|set| found.is_part_of(set)) || is_marked && after.is_some_and(|set| found.is_part_of(set))
                };
                let is_partial = resumed && !capabilities.conditional && rows.clone().all(|row| row.observed.value.as_ref().is_some_and(|found| is_ours(row, found)));
                let observed = combined(key, rows.clone()).or_else(|refused| {
                    let held = rows.clone().filter(|_| is_partial).filter_map(|row| row.observed.value.as_ref());
                    let replaced = held.clone().find(|found| !after.is_some_and(|set| found.is_part_of(set)));
                    replaced.map(|found| Some(found.with_values(held.flat_map(|found| found.values().clone()).collect()))).ok_or(refused)
                })?;
                let is_tagged = rows.clone().all(|row| row.is_owned_by(owner));
                let is_managed = observed.as_ref().is_none_or(|found| Some(found) == prior || Some(found) == after && (resumed || is_tagged) || is_partial);
                let is_unobstructed = at_name
                    .map(|row| &row.observed.key)
                    .filter(|other| *other != key && (other.kind == RecordType::CNAME || key.kind == RecordType::CNAME))
                    .filter(|other| !(capabilities.proxies && key.name == apex && matches!(other.kind, RecordType::NS | RecordType::SOA)))
                    .all(|other| previous.contains_key(other) && !desired.contains_key(other));
                let is_unowned = rows.clone().all(|row| row.owner.is_none() || row.is_owned_by(owner));
                (is_managed && is_unowned && (after.is_none() || is_unobstructed)).then(|| RecordChange::between(observed, after.cloned())).ok_or_else(|| foreign(key))
            })
            .filter_map(Result::transpose)
            .collect::<Result<_, _>>()?;
        Ok(RecordPlan { zone: self.zone.clone(), conditional: capabilities.conditional, owner, keys, expected, changes })
    }

    pub async fn apply(&self, plan: &RecordPlan) -> Result<Vec<Operation>, DnsError> {
        let provider = self.managed()?;
        self.is(&plan.zone).ok_or_else(|| DnsError::Stale(format!("the zone serving {}", plan.zone.observed.domain)))?;
        let held = self.records(Some(&plan.keys)).await?;
        let absent_from = |rows: &[Observation<Record>], others: &[Observation<Record>]| rows.iter().find(|row| !others.contains(row)).map(|row| DnsError::Stale(row.observed.key.to_string()));
        match absent_from(&plan.expected, &held).or_else(|| absent_from(&held, &plan.expected)) {
            Some(stale) => Err(stale),
            None if plan.changes.is_empty() => Ok(Vec::new()),
            None => provider.change(&self.zone, &plan.changes, &held, plan.owner).await,
        }
    }

    pub async fn present_challenge(&self, owner: Uuid, proof: &RecordSet, resumed: bool) -> Result<RecordPlan, DnsError> {
        self.challenge(owner, proof, resumed, |held| Some(held.map_or_else(|| proof.values().clone(), |values| values | proof.values()))).await
    }

    pub async fn clean_up_challenge(&self, owner: Uuid, proof: &RecordSet) -> Result<RecordPlan, DnsError> {
        self.challenge(owner, proof, true, |held| held.map(|values| values - proof.values()).filter(|values| !values.is_empty())).await
    }

    async fn challenge(&self, owner: Uuid, proof: &RecordSet, resumed: bool, next: impl Fn(Option<&BTreeSet<RData>>) -> Option<BTreeSet<RData>>) -> Result<RecordPlan, DnsError> {
        let capabilities = self.managed()?.capabilities();
        let key = proof.key();
        self.zone.observed.holding(key)?;
        (key.kind == RecordType::TXT && capabilities.accepts(proof)).ok_or_else(|| DnsError::unsupported(key))?;
        let keys = BTreeSet::from([key.clone()]);
        let expected = self.records(Some(&keys)).await?;
        let rows = expected.iter().filter(|row| row.observed.key == *key);
        let before = combined(key, rows.clone())?;
        let is_foreign = rows.filter(|row| !row.is_owned_by(owner)).filter_map(|row| row.observed.value.as_ref()).any(|set| !set.values().is_disjoint(proof.values()));
        let is_obstructed = expected.iter().any(|row| row.observed.key.kind == RecordType::CNAME) || is_foreign && (!resumed || capabilities.marks_records);
        (!is_obstructed).ok_or_else(|| foreign(key))?;
        let after = next(before.as_ref().map(RecordSet::values)).map(|values| before.as_ref().unwrap_or(proof).with_values(values));
        let changes = RecordChange::between(before, after).into_iter().collect();
        Ok(RecordPlan { zone: self.zone.clone(), conditional: capabilities.conditional, owner, keys, expected, changes })
    }
}

fn foreign(key: &RecordKey) -> DnsError { DnsError::refused(key, "another owner holds it or changed it") }

fn indexed(sets: &[RecordSet]) -> Result<BTreeMap<&RecordKey, &RecordSet>, DnsError> {
    let index = sets.iter().map(|set| (set.key(), set)).collect::<BTreeMap<_, _>>();
    match sets.iter().map(RecordSet::key).duplicates().next() {
        Some(key) => Err(DnsError::refused(key, "it occurs more than once")),
        None => Ok(index),
    }
}

fn combined<'record>(key: &RecordKey, rows: impl Iterator<Item = &'record Observation<Record>>) -> Result<Option<RecordSet>, DnsError> {
    let value = |row: &Observation<Record>| row.observed.value.clone().ok_or_else(|| row.failure.clone().map_or_else(|| foreign(key), DnsError::protocol("decode the DNS record")));
    rows.map(value).try_fold(None, |held: Option<RecordSet>, set| match (held, set?) {
        (None, set) => Ok(Some(set)),
        (Some(first), set) => {
            let is_alike = key.kind != RecordType::CNAME && (set.ttl(), set.is_proxied()) == (first.ttl(), first.is_proxied()) && first.values().is_disjoint(set.values());
            is_alike.then(|| Some(first.with_values(first.values() | set.values()))).ok_or_else(|| foreign(key))
        }
    })
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) async fn at_names<'key, T, Rows>(keys: Option<&'key BTreeSet<RecordKey>>, read: impl Fn(Option<&'key Name>) -> Rows) -> Result<Vec<T>, ProviderError>
where Rows: Future<Output = Result<Vec<T>, ProviderError>> {
    let names = keys.map_or_else(|| BTreeSet::from([None]), |keys| keys.iter().map(|key| Some(&key.name)).collect());
    join_all(names.into_iter().map(read)).await.into_iter().flatten_ok().collect()
}

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean"))]
pub(crate) async fn sequence(requests: Vec<impl Future<Output = Result<Option<Operation>, DnsError>>>) -> Result<Vec<Operation>, DnsError> {
    let mut operations = Vec::new();
    for (completed, request) in requests.into_iter().enumerate() {
        match request.await {
            Ok(operation) => operations.extend(operation),
            Err(source) if completed == 0 => return Err(source),
            Err(source) => return Err(DnsError::Partial { completed, operations, source: Box::new(source) }),
        }
    }
    Ok(operations)
}

#[cfg(any(feature = "aws", feature = "cloudflare"))]
pub(crate) fn batched<T>(changes: impl IntoIterator<Item = (Name, T)>, fits: impl Fn(&[T], &[T]) -> bool) -> Result<impl Iterator<Item = Vec<T>>, DnsError> {
    let groups = changes.into_iter().into_group_map().into_iter().sorted_unstable_by(|(left, _), (right, _)| left.cmp(right));
    let groups = groups.map(|(name, group)| fits(&[], &group).then_some(group).ok_or_else(|| DnsError::refused(name, "its changes exceed one provider batch")));
    Ok(groups.collect::<Result<Vec<_>, _>>()?.into_iter().coalesce(move |mut batch, group| {
        if fits(&batch, &group) {
            batch.extend(group);
            Ok(batch)
        } else {
            Err((batch, group))
        }
    }))
}

#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
pub(crate) fn row_changes<'plan>(changes: &'plan [RecordChange], held: &'plan [Observation<Record>]) -> (Vec<&'plan Observation<Record>>, Vec<(&'plan RecordSet, &'plan RData)>) {
    let desired = changes.iter().map(|change| (change.key(), change.desired())).collect::<BTreeMap<_, _>>();
    let is_kept = |row: &Observation<Record>, want: Option<&RecordSet>| want.zip(row.observed.value.as_ref()).is_some_and(|(want, found)| found.is_part_of(want));
    let (kept, removed): (Vec<_>, Vec<_>) = held.iter().filter_map(|row| desired.get(&row.observed.key).map(|want| (row, *want))).partition(|(row, want)| is_kept(row, *want));
    let retained = kept.iter().filter_map(|(row, _)| row.observed.value.as_ref()).flat_map(|set| set.values().iter().map(move |data| (set.key(), data))).collect::<BTreeSet<_>>();
    let added = desired.values().flatten().flat_map(|set| set.values().iter().map(move |data| (*set, data))).filter(|(set, data)| !retained.contains(&(set.key(), *data)));
    (removed.into_iter().map(|(row, _)| row).collect(), added.collect())
}
