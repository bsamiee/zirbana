use core::iter;
use std::collections::{BTreeMap, BTreeSet};

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google"))]
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
use itertools::EitherOrBoth;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::ProviderError;
use zirbana_accounts::{Observation, Operation};

use crate::errors::DnsError;
use crate::records::{RecordKey, RecordSet, Ttl};
use crate::zones::{Zone, ZoneClient};

// --- [VALUES] --------------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google"))]
const CONCURRENT_READS: usize = 8;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDS]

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

// --- [CAPABILITIES]

#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    pub conditional: bool,
    pub proxies: bool,
    pub marks_records: bool,
    pub minimum_ttl: u32,
    pub unsupported: &'static [RecordType],
}

impl Capabilities {
    fn accept(self, set: &RecordSet) -> Result<(), DnsError> {
        let key = set.key();
        match set.ttl() {
            _ if self.unsupported.contains(&key.kind) => Err(DnsError::unsupported(key)),
            _ if set.is_proxied() && !self.proxies => Err(DnsError::refused(key, "the provider proxies no records")),
            Ttl::Automatic if !self.proxies => Err(DnsError::refused(key, "the provider needs its TTL in seconds")),
            Ttl::Seconds(seconds) if seconds < self.minimum_ttl => Err(DnsError::refused(key, "its TTL is below what the provider serves")),
            Ttl::Automatic | Ttl::Seconds(_) => Ok(()),
        }
    }

    fn fit<'set>(self, apex: &Name, desired: impl Iterator<Item = &'set RecordSet> + Clone, others: impl Iterator<Item = &'set Observation<Record>>) -> Result<(), DnsError> {
        let wanted = desired.map(|set| (set.key(), Some(set)));
        let standing = others.map(|row| (&row.observed.key, row.observed.value.as_ref())).chain(wanted.clone()).into_group_map_by(|(key, _)| &key.name);
        let excludes = |(alias, set): (&RecordKey, Option<&RecordSet>), other: &RecordKey| match (alias.kind, other.kind) {
            (RecordType::CNAME, RecordType::A | RecordType::AAAA) => true,
            (RecordType::CNAME, kind) if kind != RecordType::CNAME => !self.proxies || alias.name != *apex && !set.is_some_and(RecordSet::is_proxied),
            _ => false,
        };
        let mut beside = wanted.flat_map(|own| standing.get(&own.0.name).into_iter().flatten().map(move |other| (own, *other)));
        let crowded = beside.find(|&(own, other)| excludes(own, other.0) || excludes(other, own.0));
        crowded.map_or(Ok(()), |((own, _), (other, _))| Err(DnsError::refused(format_args!("{own} beside {other}"), "a CNAME leaves no room for other records of its name")))
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordChange {
    Create(RecordSet),
    Update { previous: RecordSet, desired: RecordSet },
    Delete(RecordSet),
}

impl RecordChange {
    fn between(previous: Option<RecordSet>, desired: Option<RecordSet>) -> Option<Self> {
        match (previous, desired) {
            (None, desired) => desired.map(Self::Create),
            (Some(previous), None) => Some(Self::Delete(previous)),
            (Some(previous), Some(desired)) => Some(Self::Update { previous, desired }),
        }
    }

    #[must_use]
    pub const fn key(&self) -> &RecordKey {
        match self {
            Self::Create(set) | Self::Delete(set) | Self::Update { previous: set, .. } => set.key(),
        }
    }

    #[must_use]
    pub const fn previous(&self) -> Option<&RecordSet> {
        match self {
            Self::Update { previous: set, .. } | Self::Delete(set) => Some(set),
            Self::Create(_) => None,
        }
    }

    #[must_use]
    pub const fn desired(&self) -> Option<&RecordSet> {
        match self {
            Self::Create(set) | Self::Update { desired: set, .. } => Some(set),
            Self::Delete(_) => None,
        }
    }

    fn concerns(&self, row: &Observation<Record>) -> bool {
        let states = |found: &RecordSet| [self.previous(), self.desired()].into_iter().flatten().any(|set| found.is_part_of(set));
        row.observed.key == *self.key() && row.observed.value.as_ref().is_some_and(states)
    }
}

struct Claim<'plan> {
    key: &'plan RecordKey,
    owner: Uuid,
    previous: Option<&'plan RecordSet>,
    desired: Option<&'plan RecordSet>,
    is_resumed: bool,
    capabilities: Capabilities,
}

impl Claim<'_> {
    fn change(&self, rows: &[&Observation<Record>]) -> Result<Option<RecordChange>, DnsError> {
        let found = rows.iter().map(|row| readable(row)).collect::<Result<Vec<_>, _>>()?;
        let holds = |set: &RecordSet| found.iter().all(|part| part.is_part_of(set)) && found.iter().flat_map(|part| part.values()).sorted().eq(set.values());
        let is_desired = |part: &RecordSet| self.desired.is_some_and(|set| part.is_part_of(set));
        let is_written = |row: &Observation<Record>| row.is_owned_by(self.owner) || self.is_resumed && !self.capabilities.marks_records;
        let is_ours = |(row, part): (&&Observation<Record>, &&RecordSet)| self.previous.is_some_and(|set| part.is_part_of(set)) || is_desired(part) && is_written(row);

        let is_anothers = rows.iter().any(|row| row.owner.is_some() && !row.is_owned_by(self.owner));
        let is_known = iter::zip(rows, &found).all(is_ours);
        let is_published = self.previous.is_some_and(holds);
        let is_interrupted = is_known && self.is_resumed && !self.capabilities.conditional;
        match self.desired {
            _ if is_anothers => Err(foreign(self.key)),
            Some(desired) if is_known && holds(desired) => Ok(None),
            desired if found.is_empty() || is_published || is_interrupted => {
                let replaced_first = found.iter().copied().sorted_by_key(|part| is_desired(part));
                Ok(RecordChange::between(whole(replaced_first), desired.cloned()))
            }
            _ => Err(foreign(self.key)),
        }
    }
}

// --- [PLANS]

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

    fn outcome(&self, capabilities: Capabilities, now: &[Observation<Record>], moved: &RecordKey, failure: DnsError) -> Result<Vec<Operation>, DnsError> {
        let remaining = self.changes.iter().map(|change| {
            let rows = now.iter().filter(|row| row.observed.key == *change.key()).collect::<Vec<_>>();
            Claim { key: change.key(), owner: self.owner, previous: change.previous(), desired: change.desired(), is_resumed: true, capabilities }.change(&rows)
        });
        let remaining = iter::zip(&self.changes, remaining).collect::<Vec<_>>();
        let completed = remaining.iter().filter(|(_, left)| matches!(left, Ok(None))).count();
        let has_progressed = remaining.iter().any(|(change, left)| match left {
            Ok(Some(RecordChange::Create(_))) | Err(_) => false,
            Ok(left) => left.as_ref() != Some(*change),
        });
        let disputed = remaining.iter().find(|(_, left)| left.is_err()).map(|(change, _)| change.key());
        let (operations, source) = match failure {
            DnsError::Partial { operations, source, .. } => (operations, source),
            failure => (Vec::new(), Box::new(failure)),
        };
        match disputed {
            _ if completed == self.changes.len() => Ok(operations),
            disputed if !has_progressed => Err(DnsError::Stale(disputed.unwrap_or(moved).to_string())),
            disputed => Err(DnsError::Partial { completed, operations, source: disputed.map_or(source, |key| Box::new(DnsError::Stale(key.to_string()))) }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

impl ZoneClient {
    pub async fn plan(&self, owner: Uuid, previous: &[RecordSet], desired: &[RecordSet], resumed: bool) -> Result<RecordPlan, DnsError> {
        let capabilities = self.managed()?.capabilities();
        let (previous, desired) = (indexed(previous)?, indexed(desired)?);
        let keys = previous.keys().chain(desired.keys()).copied().cloned().collect::<BTreeSet<_>>();
        keys.iter().try_for_each(|key| self.zone.observed.holding(key).map(drop))?;
        desired.values().try_for_each(|set| capabilities.accept(set))?;
        let expected = self.records(Some(&keys)).await?;
        let others = expected.iter().filter(|row| !keys.contains(&row.observed.key));
        capabilities.fit(&self.zone.observed.apex()?, desired.values().copied(), others)?;
        let rows = expected.iter().into_group_map_by(|row| &row.observed.key);
        let claims = keys.iter().map(|key| {
            let claim = Claim { key, owner, previous: previous.get(key).copied(), desired: desired.get(key).copied(), is_resumed: resumed, capabilities };
            claim.change(rows.get(key).map_or_default(Vec::as_slice))
        });
        let changes = claims.filter_map(Result::transpose).collect::<Result<_, _>>()?;
        Ok(RecordPlan { zone: self.zone.clone(), conditional: capabilities.conditional, owner, keys, expected, changes })
    }

    pub async fn apply(&self, plan: &RecordPlan) -> Result<Vec<Operation>, DnsError> {
        let provider = self.managed()?;
        self.is(&plan.zone).ok_or_else(|| DnsError::Stale(format!("the zone serving {}", plan.zone.observed.domain)))?;
        let held = self.records(Some(&plan.keys)).await?;
        differing(&plan.expected, &held).map_or(Ok(()), |key| Err(DnsError::Stale(key.to_string())))?;
        let (claimed, others): (Vec<_>, Vec<_>) = held.into_iter().partition(|row| plan.changes.iter().any(|change| change.concerns(row)));
        let changed = match plan.changes.as_slice() {
            [] => Ok(Vec::new()),
            changes => provider.change(&self.zone, changes, &claimed, plan.owner).await,
        };
        match changed {
            Ok(operations) => Ok(operations),
            Err(failure) => {
                let now = self.records(Some(&plan.keys)).await.map(|rows| rows.into_iter().filter(|row| !others.contains(row)).collect::<Vec<_>>());
                match &now {
                    Ok(now) if let Some(moved) = differing(&claimed, now) => plan.outcome(provider.capabilities(), now, moved, failure),
                    Ok(_) | Err(_) => Err(failure),
                }
            }
        }
    }
}

// --- [CHALLENGES]

impl ZoneClient {
    pub async fn present_challenge(&self, owner: Uuid, proof: &RecordSet, resumed: bool) -> Result<RecordPlan, DnsError> {
        let present = |held: &[&RecordSet]| {
            let proven = held.iter().flat_map(|set| set.values()).collect::<BTreeSet<_>>();
            let missing = proof.values().iter().filter(|value| !proven.contains(value));
            let joined = held.first().and_then(|first| whole(held.iter().copied().filter(|set| set.ttl() == first.ttl())));
            let values = joined.iter().flat_map(RecordSet::values).chain(missing).cloned().collect();
            let desired = joined.as_ref().unwrap_or(proof).with_values(values);
            (joined, Some(desired))
        };
        self.challenge(owner, proof, resumed, present).await
    }

    pub async fn clean_up_challenge(&self, owner: Uuid, proof: &RecordSet) -> Result<RecordPlan, DnsError> {
        let clean_up = |held: &[&RecordSet]| {
            let proven = whole(held.iter().copied().filter(|set| !set.values().is_disjoint(proof.values())));
            let left = proven.as_ref().map(|set| (set, set.values() - proof.values())).filter(|(_, values)| !values.is_empty());
            let left = left.map(|(set, values)| set.with_values(values));
            (proven, left)
        };
        self.challenge(owner, proof, true, clean_up).await
    }

    async fn challenge(&self, owner: Uuid, proof: &RecordSet, resumed: bool, step: impl Fn(&[&RecordSet]) -> (Option<RecordSet>, Option<RecordSet>)) -> Result<RecordPlan, DnsError> {
        let capabilities = self.managed()?.capabilities();
        let key = proof.key();
        self.zone.observed.holding(key)?;
        (key.kind == RecordType::TXT).ok_or_else(|| DnsError::refused(key, "a challenge is proven by a TXT record"))?;
        capabilities.accept(proof)?;
        let keys = BTreeSet::from([key.clone()]);
        let expected = self.records(Some(&keys)).await?;
        let (rows, others): (Vec<_>, Vec<_>) = expected.iter().partition(|row| row.observed.key == *key);
        let held = rows.iter().map(|row| readable(row)).collect::<Result<Vec<_>, _>>()?;
        let is_anothers = iter::zip(&rows, &held).any(|(row, set)| !row.is_owned_by(owner) && !set.values().is_disjoint(proof.values()));
        (!is_anothers || resumed && !capabilities.marks_records).ok_or_else(|| foreign(key))?;
        let (previous, desired) = step(&held);
        capabilities.fit(&self.zone.observed.apex()?, desired.iter(), others.into_iter())?;
        let changes = (previous != desired).then(|| RecordChange::between(previous, desired)).flatten().into_iter().collect();
        Ok(RecordPlan { zone: self.zone.clone(), conditional: capabilities.conditional, owner, keys, expected, changes })
    }
}

fn foreign(key: &RecordKey) -> DnsError { DnsError::refused(key, "another owner holds it or changed it") }

fn readable(row: &Observation<Record>) -> Result<&RecordSet, DnsError> {
    let key = &row.observed.key;
    row.observed.value.as_ref().ok_or_else(|| match &row.failure {
        Some(reason) => DnsError::protocol(format!("read {key}"))(reason.clone()),
        None => DnsError::refused(key, "it holds an alias or a routing policy of the provider, which a record set does not state"),
    })
}

fn whole<'set>(parts: impl IntoIterator<Item = &'set RecordSet>) -> Option<RecordSet> {
    let mut parts = parts.into_iter().peekable();
    let first = parts.peek().copied()?;
    Some(first.with_values(parts.flat_map(RecordSet::values).cloned().collect()))
}

fn differing<'rows>(before: &'rows [Observation<Record>], now: &'rows [Observation<Record>]) -> Option<&'rows RecordKey> {
    let gone = before.iter().find(|row| !now.contains(row));
    gone.or_else(|| now.iter().find(|row| !before.contains(row))).map(|row| &row.observed.key)
}

fn indexed(sets: &[RecordSet]) -> Result<BTreeMap<&RecordKey, &RecordSet>, DnsError> {
    match sets.iter().map(RecordSet::key).duplicates().next() {
        Some(key) => Err(DnsError::refused(key, "it occurs more than once")),
        None => Ok(sets.iter().map(|set| (set.key(), set)).collect()),
    }
}

// --- [REQUESTS]

#[cfg(any(feature = "aws", feature = "digitalocean", feature = "google"))]
pub(crate) async fn at_names<'key, T, Rows>(keys: Option<&'key BTreeSet<RecordKey>>, read: impl Fn(Option<&'key Name>) -> Rows) -> Result<Vec<T>, ProviderError>
where Rows: Future<Output = Result<Vec<T>, ProviderError>> {
    let names = keys.map_or_else(|| BTreeSet::from([None]), |keys| keys.iter().map(|key| Some(&key.name)).collect());
    let reads = names.into_iter().map(read).collect::<Vec<_>>();
    let rows = stream::iter(reads).buffered(CONCURRENT_READS).try_collect::<Vec<_>>().await?;
    Ok(rows.into_iter().flatten().collect())
}

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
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

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "google"))]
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
pub(crate) fn row_changes<'plan>(
    changes: &'plan [RecordChange],
    held: &'plan [Observation<Record>],
) -> Vec<(&'plan RecordKey, EitherOrBoth<&'plan Observation<Record>, (&'plan RecordSet, &'plan RData)>)> {
    let at_key = |change: &'plan RecordChange| {
        let is_kept = |row: &Observation<Record>| row.observed.value.as_ref().zip(change.desired()).is_some_and(|(found, set)| found.is_part_of(set));
        let data = |row: &'plan Observation<Record>| row.observed.value.as_ref().and_then(|found| found.values().first());
        let wanted = change.desired().into_iter().flat_map(|set| set.values().iter().map(move |value| (set, value)));
        let rows = held.iter().filter(|row| row.observed.key == *change.key()).sorted_by_key(|row| (data(row), !is_kept(row)));
        let (matched, single): (Vec<_>, Vec<_>) = rows.merge_join_by(wanted, |row, (_, wanted)| data(row).cmp(&Some(*wanted))).partition(EitherOrBoth::is_both);
        let spare = single.iter().copied().filter_map(EitherOrBoth::left);
        let missing = single.iter().copied().filter_map(EitherOrBoth::right);
        let rewritten = matched.into_iter().filter(|pair| pair.left().is_some_and(|row| !is_kept(row)));
        rewritten.chain(spare.zip_longest(missing)).map(|pair| (change.key(), pair)).collect::<Vec<_>>()
    };
    changes.iter().flat_map(at_key).collect()
}
