use core::cmp::Ordering;
#[cfg(any(feature = "aws", feature = "google"))]
use core::convert::identity;
use core::iter;
use std::collections::BTreeSet;

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use futures::{StreamExt, stream};
#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use hickory_resolver::proto::rr::Name;
#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
use hickory_resolver::proto::rr::RData;
use hickory_resolver::proto::rr::RecordType;
#[cfg(any(feature = "aws", feature = "google"))]
use itertools::Either;
#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
use itertools::EitherOrBoth;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::ProviderError;
#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::http::gather;
use zirbana_accounts::{Observation, Operation};

use crate::errors::DnsError;
use crate::publications::Publication;
#[cfg(any(feature = "aws", feature = "google"))]
use crate::records::presentation::TextForm;
use crate::records::{RecordKey, RecordSet, Ttl};
use crate::zones::ZoneClient;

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
            Ttl::Automatic if !self.proxies => Err(DnsError::refused(key, "the provider needs its TTL in seconds and proxies no records")),
            Ttl::Seconds(seconds) if seconds < self.minimum_ttl => Err(DnsError::refused(key, "its TTL is below what the provider serves")),
            Ttl::Automatic | Ttl::Seconds(_) => Ok(()),
        }
    }

    fn fit(self, publication: &Publication, rows: &[Observation<Record>]) -> Result<(), DnsError> {
        let (apex, keys) = (publication.zone.observed.apex()?, publication.keys());
        let wanted = publication.desired.iter().map(|set| (set.key(), Some(set)));
        let others = rows.iter().map(|row| (&row.observed.key, row.observed.value.as_ref())).filter(|(key, _)| !keys.contains(*key));
        let standing = wanted.clone().chain(others).collect::<Vec<_>>();
        let crowds = |(alias, set): (&RecordKey, Option<&RecordSet>), other: &RecordKey| {
            let is_flattened = self.proxies && (alias.name == apex || set.is_some_and(RecordSet::is_proxied));
            let is_beside = alias.name == other.name && alias.kind == RecordType::CNAME && other.kind != RecordType::CNAME;
            is_beside && (!is_flattened || matches!(other.kind, RecordType::A | RecordType::AAAA))
        };
        let crowded = wanted.cartesian_product(&standing).find(|(own, other)| crowds(*own, other.0) || crowds(**other, own.0));
        crowded.map_or(Ok(()), |((own, _), (other, _))| Err(DnsError::refused(format_args!("{own} beside {other}"), "a CNAME leaves no room for other records of its name")))
    }
}

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordChange {
    pub key: RecordKey,
    pub previous: Vec<RecordSet>,
    pub desired: Option<RecordSet>,
}

impl RecordChange {
    fn remaining(&self, owner: Uuid, capabilities: Capabilities, rows: &[Observation<Record>], accepted: &[Observation<Record>], resumed: bool) -> Result<Option<Self>, DnsError> {
        let own = rows.iter().filter(|row| row.observed.key == self.key).map(|row| {
            let (found, is_marked) = (readable(row)?, row.is_owned_by(owner));
            let is_accepted = row.owner.is_none() || is_marked || accepted.iter().any(|earlier| earlier.owner == row.owner);
            let is_written = found.is_part_of(&self.desired) && (is_marked || resumed && !capabilities.marks_records);
            (is_accepted && (is_written || found.is_part_of(&self.previous))).then_some(found).ok_or_else(|| foreign(&self.key))
        });
        match merged(own.collect::<Result<Vec<_>, _>>()?) {
            standing if standing.iter().eq(&self.desired) => Ok(None),
            standing if resumed || standing.is_empty() || standing == self.previous => Ok(Some(Self { key: self.key.clone(), previous: standing, desired: self.desired.clone() })),
            _ => Err(foreign(&self.key)),
        }
    }

    fn turn(&self, all: &[Self]) -> Ordering {
        let needs_room = |other: &Self| other.desired.is_some() && other.key.name == self.key.name && [other.key.kind, self.key.kind].contains(&RecordType::CNAME);
        match self.desired {
            Some(_) => Ordering::Equal,
            None if all.iter().any(needs_room) => Ordering::Less,
            None => Ordering::Greater,
        }
    }
}

// --- [PLANS]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordPlan {
    publication: Publication,
    expected: Vec<Observation<Record>>,
    changes: Vec<RecordChange>,
}

impl RecordPlan {
    #[must_use]
    pub const fn publication(&self) -> &Publication { &self.publication }
    #[must_use]
    pub fn changes(&self) -> &[RecordChange] { &self.changes }

    #[must_use]
    pub fn is_begun(&self) -> bool {
        let (keys, previous) = (self.publication.keys(), merged(&self.publication.previous));
        let rows = self.expected.iter().filter(|row| keys.contains(&row.observed.key));
        merged(rows.filter_map(|row| row.observed.value.as_ref())).iter().any(|set| !previous.contains(set))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

impl Publication {
    fn keys(&self) -> BTreeSet<RecordKey> { iter::chain(&self.previous, &self.desired).map(RecordSet::key).cloned().collect() }
}

impl ZoneClient {
    pub async fn plan(&self, publication: &Publication, resumed: bool) -> Result<RecordPlan, DnsError> {
        self.serves(publication)?;
        let Some(provider) = &self.provider else { return Ok(RecordPlan { publication: publication.clone(), expected: Vec::new(), changes: Vec::new() }) };
        let (expected, capabilities) = (self.surveyed(publication).await?, provider.capabilities());
        capabilities.fit(publication, &expected)?;
        let left = publication.keys().into_iter().filter_map(|key| {
            let previous = merged(publication.previous.iter().filter(|set| *set.key() == key));
            let desired = publication.desired.iter().find(|set| *set.key() == key).cloned();
            let change = RecordChange { key, previous, desired };
            change.remaining(publication.owner, capabilities, &expected, &[], resumed).transpose()
        });
        let left = left.collect::<Result<Vec<_>, _>>()?;
        let changes = left.iter().sorted_by_key(|change| change.turn(&left)).cloned().collect();
        Ok(RecordPlan { publication: publication.clone(), expected, changes })
    }

    pub async fn apply(&self, plan: &RecordPlan) -> Result<Vec<Operation>, DnsError> {
        self.serves(&plan.publication)?;
        let [_, ..] = plan.changes.as_slice() else { return Ok(Vec::new()) };
        let held = self.records(Some(&plan.publication.keys())).await?;
        check_unchanged(&plan.expected, &held)?;
        self.send(plan).await
    }

    pub(crate) async fn send(&self, RecordPlan { publication, expected, changes }: &RecordPlan) -> Result<Vec<Operation>, DnsError> {
        let [_, ..] = changes.as_slice() else { return Ok(Vec::new()) };
        let provider = self.managed()?;
        let stated = || changes.iter().flat_map(|change| iter::chain(&change.previous, &change.desired));
        let is_concerned = |row: &Observation<Record>| row.observed.value.as_ref().is_some_and(|found| found.is_part_of(stated()));
        let (claimed, others): (Vec<_>, Vec<_>) = expected.iter().cloned().partition(is_concerned);
        let failure = match provider.change(&self.zone, changes, &claimed, publication.owner).await {
            Ok(operations) => return Ok(operations),
            Err(failure) => failure,
        };
        let Ok(mut now) = self.records(Some(&publication.keys())).await else { return Err(failure) };
        let sets = |rows: &[Observation<Record>]| rows.iter().filter(|row| is_concerned(row)).map(|row| row.observed.value.clone()).sorted();
        if sets(&claimed).eq(sets(&now)) {
            return check_unchanged(expected, &now).and(Err(failure));
        }
        now.retain(|row| !others.contains(row));
        let standing = changes.iter().filter_map(|change| match change.remaining(publication.owner, provider.capabilities(), &now, &claimed, true) {
            Ok(None) => Some(Ok(change.key.clone())),
            Ok(Some(_)) => None,
            Err(_) => Some(Err(DnsError::Stale(change.key.to_string()))),
        });
        let standing = standing.collect::<Result<Vec<_>, _>>()?;
        let (operations, source) = match failure {
            DnsError::Partial { operations, source, .. } => (operations, source),
            failure => (Vec::new(), Box::new(failure)),
        };
        if standing.len() == changes.len() { Ok(operations) } else { Err(DnsError::Partial { standing, operations, source }) }
    }

    pub(crate) fn serves(&self, publication: &Publication) -> Result<(), DnsError> {
        self.is(&publication.zone).ok_or_else(|| DnsError::Stale(format!("the zone serving {}", publication.zone.observed.domain)))
    }

    async fn surveyed(&self, publication: &Publication) -> Result<Vec<Observation<Record>>, DnsError> {
        let (keys, capabilities) = (publication.keys(), self.managed()?.capabilities());
        let repeated = publication.desired.iter().map(RecordSet::key).duplicates().next();
        repeated.map_or(Ok(()), |key| Err(DnsError::refused(key, "it occurs more than once")))?;
        keys.iter().try_for_each(|key| self.zone.observed.check_holds(key))?;
        publication.desired.iter().try_for_each(|set| capabilities.accept(set))?;
        self.records(Some(&keys)).await
    }
}

// --- [CHALLENGES]

impl ZoneClient {
    pub async fn present_challenge(&self, owner: Uuid, proof: &RecordSet, resumed: bool) -> Result<RecordPlan, DnsError> {
        let present = |held: &[&RecordSet]| {
            let joined = merged(held.iter().copied()).into_iter().next();
            let beside = joined.as_ref().unwrap_or(proof);
            let missing = proof.values().iter().filter(|value| !held.iter().any(|set| set.values().contains(value)));
            let desired = beside.with_values(beside.values().iter().chain(missing).cloned().collect());
            (joined.into_iter().collect(), Some(desired))
        };
        self.challenge(owner, proof, resumed, present).await
    }

    pub async fn clean_up_challenge(&self, owner: Uuid, proof: &RecordSet) -> Result<RecordPlan, DnsError> {
        let clean_up = |held: &[&RecordSet]| {
            let proven = merged(held.iter().copied().filter(|set| !set.values().is_disjoint(proof.values())));
            let left = proven.iter().map(|set| set.with_values(set.values() - proof.values())).find(|set| !set.values().is_empty());
            (proven, left)
        };
        self.challenge(owner, proof, true, clean_up).await
    }

    async fn challenge(&self, owner: Uuid, proof: &RecordSet, resumed: bool, step: impl Fn(&[&RecordSet]) -> (Vec<RecordSet>, Option<RecordSet>)) -> Result<RecordPlan, DnsError> {
        let (key, capabilities) = (proof.key(), self.managed()?.capabilities());
        (key.kind == RecordType::TXT).ok_or_else(|| DnsError::refused(key, "a challenge is proven by a TXT record"))?;
        let expected = self.surveyed(&Publication::new(self.zone.clone(), owner, vec![proof.clone()])).await?;
        let rows = expected.iter().filter(|row| row.observed.key == *key).collect::<Vec<_>>();
        let held = rows.iter().map(|row| readable(row)).collect::<Result<Vec<_>, _>>()?;
        let is_anothers = iter::zip(&rows, &held).any(|(row, set)| !row.is_owned_by(owner) && !set.values().is_disjoint(proof.values()));
        (!is_anothers || resumed && !capabilities.marks_records).ok_or_else(|| foreign(key))?;
        let (previous, desired) = step(&held);
        let publication = Publication { previous: previous.clone(), ..Publication::new(self.zone.clone(), owner, desired.iter().cloned().collect()) };
        capabilities.fit(&publication, &expected)?;
        let changes = previous.iter().ne(&desired).then(|| RecordChange { key: key.clone(), previous, desired }).into_iter().collect();
        Ok(RecordPlan { publication, expected, changes })
    }
}

fn foreign(key: &RecordKey) -> DnsError { DnsError::refused(key, "another owner holds it or changed it") }

fn readable(row: &Observation<Record>) -> Result<&RecordSet, DnsError> {
    let key = &row.observed.key;
    row.observed.value.as_ref().ok_or_else(|| match &row.failure {
        Some(reason) => DnsError::protocol(format_args!("read {key}"))(reason.clone()),
        None => DnsError::refused(key, "it holds an alias or a routing policy of the provider, which a record set does not state"),
    })
}

fn check_unchanged(expected: &[Observation<Record>], now: &[Observation<Record>]) -> Result<(), DnsError> {
    let moved = iter::chain(expected, now).find(|row| !expected.contains(row) || !now.contains(row));
    moved.map_or(Ok(()), |row| Err(DnsError::Stale(row.observed.key.to_string())))
}

fn merged<'set>(parts: impl IntoIterator<Item = &'set RecordSet>) -> Vec<RecordSet> {
    parts.into_iter().sorted().fold(Vec::new(), |mut sets: Vec<RecordSet>, part| {
        match sets.last_mut() {
            Some(last) if last.with_values(part.values().clone()) == *part && last.values().is_disjoint(part.values()) => *last = last.with_values(last.values() | part.values()),
            _ => sets.push(part.clone()),
        }
        sets
    })
}

// --- [REQUESTS]

#[cfg(any(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) async fn sequence(names: impl IntoIterator<Item = impl IntoIterator<Item = impl Future<Output = Result<Option<Operation>, ProviderError>>>>) -> Result<Vec<Operation>, DnsError> {
    const CONCURRENT_NAMES: usize = 8;
    let answers = names.into_iter().map(|requests| gather(stream::iter(requests.into_iter().collect_vec()).buffered(1))).collect_vec();
    let (made, failures): (Vec<_>, Vec<_>) = stream::iter(answers).buffered(CONCURRENT_NAMES).unzip().await;
    let made = made.concat();
    match failures.into_iter().flatten().min_by_key(ProviderError::is_rejected) {
        Some(source) if made.is_empty() => Err(source.into()),
        Some(source) => Err(DnsError::Partial { standing: Vec::new(), operations: made.into_iter().flatten().collect(), source: Box::new(source.into()) }),
        None => Ok(made.into_iter().flatten().collect()),
    }
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(crate) fn batched<'plan, T>(rows: impl IntoIterator<Item = (&'plan Name, T)>, fits: impl Fn(&[T], &[T]) -> bool) -> impl Iterator<Item = Vec<T>> {
    let groups = rows.into_iter().into_group_map().into_iter().sorted_unstable_by_key(|(name, _)| *name);
    groups.map(|(_, group)| group).coalesce(move |mut batch, group| {
        if fits(&batch, &group) {
            batch.extend(group);
            Ok(batch)
        } else {
            Err((batch, group))
        }
    })
}

#[cfg(any(feature = "aws", feature = "google"))]
pub(crate) fn set_batches<'plan>(
    changes: &'plan [RecordChange],
    held: &'plan [Observation<Record>],
    form: TextForm,
) -> Result<impl Iterator<Item = (Vec<(&'plan RecordKey, u32, Vec<String>)>, Vec<(&'plan RecordKey, u32, Vec<String>)>)>, DnsError> {
    let replaced = held.iter().filter_map(|row| Some((row.observed.value.as_ref()?, &row.observed.native)));
    let deleted = replaced.map(|(set, texts)| Ok(Either::Left((set.key(), set.seconds()?, Vec::<String>::deserialize(texts).map_err(DnsError::protocol("read the held record data"))?))));
    let created = changes.iter().filter_map(|change| change.desired.as_ref()).map(|set| Ok(Either::Right((set.key(), set.seconds()?, set.values().iter().map(|value| form.write(value)).collect()))));
    let rows = deleted.chain(created).map_ok(|row| (&row.as_ref().into_inner().0.name, row)).collect::<Result<Vec<_>, DnsError>>()?;
    let batches = batched(rows, |batch, group| {
        let texts = || batch.iter().chain(group).flat_map(|row| &row.as_ref().into_inner().2);
        texts().count() <= 1_000 && texts().map(|text| text.chars().count()).sum::<usize>() <= 32_000
    });
    Ok(batches.map(|batch| batch.into_iter().partition_map(identity)))
}

#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
pub(crate) fn row_changes<'plan>(changes: &'plan [RecordChange], held: &'plan [Observation<Record>]) -> Vec<(&'plan Name, EitherOrBoth<&'plan Observation<Record>, (&'plan RecordSet, &'plan RData)>)> {
    let at_key = |change: &'plan RecordChange| {
        let is_kept = |row: &Observation<Record>| row.observed.value.as_ref().is_some_and(|found| found.is_part_of(&change.desired));
        let data = |row: &'plan Observation<Record>| row.observed.value.as_ref().and_then(|found| found.values().first());
        let wanted = change.desired.iter().flat_map(|set| set.values().iter().map(move |value| (set, value)));
        let rows = held.iter().filter(|row| row.observed.key == change.key).sorted_by_key(|row| (data(row), !is_kept(row)));
        let (alike, single): (Vec<_>, Vec<_>) = rows.merge_join_by(wanted, |row, (_, wanted)| data(row).cmp(&Some(*wanted))).partition(EitherOrBoth::is_both);
        let (spare, missing): (Vec<_>, Vec<_>) = single.into_iter().map(EitherOrBoth::left_and_right).unzip();
        let rewritten = alike.into_iter().filter(|pair| pair.left().is_some_and(|row| !is_kept(row)));
        rewritten.chain(spare.into_iter().flatten().zip_longest(missing.into_iter().flatten())).map(|pair| (&change.key.name, pair)).collect::<Vec<_>>()
    };
    changes.iter().flat_map(at_key).collect()
}
