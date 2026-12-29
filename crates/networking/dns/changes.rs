use core::{cmp::Ordering, fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::{RData, RecordType};
use itertools::{Either, EitherOrBoth, Itertools};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation};

use crate::errors::DnsError;
use crate::publications::{Publication, Records};
use crate::records::{RecordKey, RecordSet, Ttl, merge_record_sets};
use crate::zones::ZoneClient;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OBSERVATIONS]

#[derive(Debug, Default)]
pub struct RecordSets {
    pub sets: Vec<RecordSet>,
    pub unread: BTreeMap<RecordKey, DnsError>,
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

// --- [CAPABILITIES]

#[derive(Debug, Clone, Copy, Default)]
pub struct Capabilities {
    pub proxies: bool,
    pub flattens_cnames: bool,
    pub marks_records: bool,
    pub minimum_ttl: u32,
    pub maximum_ttl: Option<u32>,
    pub unsupported: &'static [RecordType],
}

impl Capabilities {
    pub(crate) fn check_ttl(self, subject: impl fmt::Display, ttl: Ttl) -> Result<(), DnsError> {
        match ttl {
            Ttl::Automatic if !self.proxies => Err(DnsError::refused(subject, "the provider needs its TTL in seconds and proxies no records")),
            Ttl::Seconds(seconds) if seconds < self.minimum_ttl =>
                Err(DnsError::refused(format_args!("{subject} with a TTL of {seconds}s (minimum {}s)", self.minimum_ttl), "the TTL is below the provider minimum")),
            Ttl::Seconds(seconds) if self.maximum_ttl.is_some_and(|maximum| seconds > maximum) =>
                Err(DnsError::refused(format_args!("{subject} with a TTL of {seconds}s"), "the TTL exceeds the provider maximum")),
            Ttl::Automatic | Ttl::Seconds(_) => Ok(()),
        }
    }

    fn check_conflicts(self, publication: &Publication, rows: &[Observation<Record>]) -> Result<(), DnsError> {
        let (apex, keys) = (publication.zone.observed.apex()?, publication.keys());
        let mut desired = publication.desired().iter().map(|set| (set.key(), Some(set)));
        let others = rows.iter().map(|row| (&row.observed.key, row.observed.value.as_ref())).filter(|(key, _)| !keys.contains(*key));
        let by_name = desired.clone().chain(others).into_group_map_by(|(key, _)| &key.name);
        let conflicts = |(alias, set): (&RecordKey, Option<&RecordSet>), other: &RecordKey| {
            let is_flattened = self.flattens_cnames && alias.name == apex || set.is_some_and(RecordSet::is_proxied);
            alias.kind == RecordType::CNAME && other.kind != RecordType::CNAME && (!is_flattened || matches!(other.kind, RecordType::A | RecordType::AAAA))
        };
        desired.try_for_each(|(key, value)| {
            by_name.get(&key.name).into_iter().flatten().try_for_each(|&(other, set)| {
                let subject = format_args!("{key} beside {other}");
                match (key.kind, other.kind) {
                    _ if conflicts((key, value), other) || conflicts((other, set), key) => Err(DnsError::refused(subject, "a CNAME leaves no room for other records of its name")),
                    (kind, beside) if self.proxies && kind.is_ip_addr() && beside.is_ip_addr() && value.map(RecordSet::is_proxied) != set.map(RecordSet::is_proxied) =>
                        Err(DnsError::refused(subject, "the proxy applies to both address families at this name")),
                    _ => Ok(()),
                }
            })
        })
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
            let (observed, is_marked) = (readable(row)?, row.is_owned_by(owner));
            let is_accepted = row.owner.is_none() || is_marked || accepted.iter().any(|earlier| earlier.identity == row.identity && earlier.observed.key == self.key && earlier.owner == row.owner);
            let is_written = observed.is_part_of(&self.desired) && (is_marked || resumed && !capabilities.marks_records);
            (is_accepted && (is_written || observed.is_part_of(&self.previous))).then_some(observed).ok_or_else(|| foreign(&self.key))
        });
        match merge_record_sets(own.collect::<Result<Vec<_>, _>>()?) {
            completed if completed.iter().eq(&self.desired) => Ok(None),
            completed if resumed || completed.is_empty() || completed == self.previous => Ok(Some(Self { key: self.key.clone(), previous: completed, desired: self.desired.clone() })),
            _ => Err(foreign(&self.key)),
        }
    }

    fn write_order(&self, all: &[Self]) -> Ordering {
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
        let Records::Replace { previous, .. } = &self.publication.records else { return false };
        let keys = self.publication.keys();
        let rows = self.expected.iter().filter(|row| keys.contains(&row.observed.key));
        self.publication.zone.observed.provider.is_some() && merge_record_sets(rows.filter_map(|row| row.observed.value.as_ref())) != merge_record_sets(previous)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PUBLICATION]

impl ZoneClient {
    pub async fn record_sets(&self, records: &[RecordSet]) -> Result<RecordSets, DnsError> {
        if self.provider.is_none() {
            return self.authoritative(records).await;
        }
        let keys = records.iter().flat_map(|record| record.key().related()).collect::<BTreeSet<_>>();
        let rows = self.records(Some(&keys)).await?;
        let (sets, unread): (Vec<_>, _) = rows.iter().filter(|row| keys.contains(&row.observed.key)).partition_map(|row| match readable(row) {
            Ok(set) => Either::Left(set),
            Err(error) => Either::Right((row.observed.key.clone(), error)),
        });
        Ok(RecordSets { sets: merge_record_sets(sets), unread })
    }

    pub async fn plan(&self, publication: &Publication, resumed: bool) -> Result<RecordPlan, DnsError> {
        self.serves(publication)?;
        let (previous, desired) = match &publication.records {
            Records::Present(proof) => return self.present_challenge(publication.owner, proof, resumed).await,
            Records::CleanUp(proofs) => {
                let Some(first) = proofs.first() else { return Ok(RecordPlan { publication: publication.clone(), expected: Vec::new(), changes: Vec::new() }) };
                let proof = first.with_values(proofs.iter().flat_map(RecordSet::values).cloned().collect());
                let plan = self.clean_up_challenge(publication.owner, &proof).await?;
                return Ok(RecordPlan { publication: publication.clone(), ..plan });
            }
            Records::Replace { previous, desired } => (previous, desired),
        };
        if self.provider.is_none() {
            return Ok(RecordPlan { publication: publication.clone(), expected: Vec::new(), changes: Vec::new() });
        }
        let (expected, capabilities) = (self.observe_publication(publication).await?, self.record_capabilities());
        capabilities.check_conflicts(publication, &expected)?;
        let left = publication.keys().into_iter().filter_map(|key| {
            let previous = merge_record_sets(previous.iter().filter(|set| *set.key() == key));
            let desired = desired.iter().find(|set| *set.key() == key).cloned();
            let change = RecordChange { key, previous, desired };
            change.remaining(publication.owner, capabilities, &expected, &[], resumed).transpose()
        });
        let left = left.collect::<Result<Vec<_>, _>>()?;
        let changes = left.iter().sorted_by_key(|change| change.write_order(&left)).cloned().collect();
        Ok(RecordPlan { publication: publication.clone(), expected, changes })
    }

    pub async fn apply(&self, RecordPlan { publication, expected, changes }: &RecordPlan) -> Result<Vec<Operation>, DnsError> {
        self.serves(publication)?;
        let Some(provider) = self.provider.as_deref() else { return Ok(Vec::new()) };
        let keys = publication.keys();
        let current = self.records(Some(&keys)).await?;
        check_unchanged(expected, &current)?;
        let [_, ..] = changes.as_slice() else { return Ok(Vec::new()) };
        let (claimed, others): (Vec<_>, Vec<_>) =
            current.into_iter().partition(|row| row.observed.value.as_ref().is_some_and(|observed| observed.is_part_of(changes.iter().flat_map(|change| &change.previous))));
        let failure = match provider.change(&self.zone, changes, &claimed, publication.owner).await {
            Ok(operations) => return Ok(operations),
            Err(failure) => failure,
        };
        let Ok(mut now) = self.records(Some(&keys)).await else { return Err(failure) };
        if let Some(changed) = others.iter().find(|row| !now.contains(row)) {
            return Err(DnsError::Stale(changed.observed.key.to_string()));
        }
        now.retain(|row| !others.contains(row));
        let sets = |rows: &[Observation<Record>]| rows.iter().map(|row| row.observed.value.clone()).sorted();
        if sets(&claimed).eq(sets(&now)) {
            return check_unchanged(&claimed, &now).and(Err(failure));
        }
        self.record_capabilities().check_conflicts(publication, &now).map_err(|error| DnsError::Stale(error.to_string()))?;
        let completed = changes.iter().filter_map(|change| match change.remaining(publication.owner, self.record_capabilities(), &now, &claimed, true) {
            Ok(None) => Some(Ok(change.key.clone())),
            Ok(Some(_)) => None,
            Err(_) => Some(Err(DnsError::Stale(change.key.to_string()))),
        });
        let completed = completed.collect::<Result<Vec<_>, _>>()?;
        let (operations, source) = match failure {
            DnsError::Partial { operations, source, .. } => (operations, source),
            failure => (Vec::new(), Box::new(failure)),
        };
        if completed.len() == changes.len() { Ok(operations) } else { Err(DnsError::Partial { completed, operations, source }) }
    }

    pub(crate) fn serves(&self, publication: &Publication) -> Result<(), DnsError> {
        self.is(&publication.zone).ok_or_else(|| DnsError::Stale(format!("the zone serving {}", publication.zone.observed.domain)))
    }

    async fn observe_publication(&self, publication: &Publication) -> Result<Vec<Observation<Record>>, DnsError> {
        let (keys, capabilities) = (publication.keys(), self.record_capabilities());
        let repeated = publication.desired().iter().map(RecordSet::key).duplicates().next();
        repeated.map_or(Ok(()), |key| Err(DnsError::refused(key, "it occurs more than once")))?;
        keys.iter().try_for_each(|key| self.zone.observed.check_record_name(key))?;
        publication.desired().iter().try_for_each(|set| {
            (!capabilities.unsupported.contains(&set.key().kind)).ok_or_else(|| DnsError::unsupported(set.key()))?;
            capabilities.check_ttl(set.key(), set.ttl())
        })?;
        self.records(Some(&keys)).await
    }
}

// --- [CHALLENGES]

impl ZoneClient {
    pub async fn present_challenge(&self, owner: Uuid, proof: &RecordSet, resumed: bool) -> Result<RecordPlan, DnsError> {
        let present = |current: &[&RecordSet], missing: &BTreeSet<_>| {
            let joined = merge_record_sets(current.iter().copied()).into_iter().next();
            let beside = joined.as_ref().unwrap_or(proof);
            let desired = beside.with_values(beside.values() | missing);
            let target = beside.with_values(proof.values().clone());
            Ok((joined.into_iter().collect(), Some(desired), Some(target)))
        };
        self.challenge(owner, proof, resumed, present).await
    }

    pub async fn clean_up_challenge(&self, owner: Uuid, proof: &RecordSet) -> Result<RecordPlan, DnsError> {
        let clean_up = |current: &[&RecordSet], _: &BTreeSet<_>| {
            let proven = merge_record_sets(current.iter().copied().filter(|set| !set.values().is_disjoint(proof.values())));
            let left = proven.iter().map(|set| set.with_values(set.values() - proof.values())).filter(|set| !set.values().is_empty());
            let left = left.at_most_one().map_err(|_| DnsError::refused(proof.key(), "removing the proof would combine unrelated records with different lifetimes"))?;
            Ok((proven, left, None))
        };
        self.challenge(owner, proof, true, clean_up).await
    }

    async fn challenge(
        &self,
        owner: Uuid,
        proof: &RecordSet,
        resumed: bool,
        step: impl FnOnce(&[&RecordSet], &BTreeSet<RData>) -> Result<(Vec<RecordSet>, Option<RecordSet>, Option<RecordSet>), DnsError>,
    ) -> Result<RecordPlan, DnsError> {
        let (key, capabilities) = (proof.key(), self.record_capabilities());
        (key.kind == RecordType::TXT).ok_or_else(|| DnsError::refused(key, "a challenge is proven by a TXT record"))?;
        let expected = self.observe_publication(&Publication::new(self.zone.clone(), owner, vec![proof.clone()])).await?;
        let rows = expected.iter().filter(|row| row.observed.key == *key).collect::<Vec<_>>();
        let current = rows.iter().map(|row| readable(row)).collect::<Result<Vec<_>, _>>()?;
        let foreign_proof = iter::zip(&rows, &current).any(|(row, set)| !row.is_owned_by(owner) && !set.values().is_disjoint(proof.values()));
        (!foreign_proof || resumed && !capabilities.marks_records).ok_or_else(|| foreign(key))?;
        let observed = current.iter().filter(|set| !set.values().is_disjoint(proof.values())).map(|set| set.with_values(set.values() & proof.values()));
        let missing = proof.values().iter().filter(|value| !current.iter().any(|set| set.values().contains(value))).cloned().collect::<BTreeSet<_>>();
        let (previous, desired, target) = step(&current, &missing)?;
        let absent = (target.is_none() && !missing.is_empty()).then(|| proof.with_values(missing));
        let records = target.map_or_else(|| Records::CleanUp(observed.chain(absent).collect()), Records::Present);
        let publication = Publication { zone: self.zone.clone(), owner, records, cached: Vec::new() };
        capabilities.check_conflicts(&publication, &expected)?;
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
    let order = |left: &&Observation<Record>, right: &&Observation<Record>| left.identity.cmp(&right.identity);
    expected.iter().sorted_unstable_by(order).zip_longest(now.iter().sorted_unstable_by(order)).try_for_each(|pair| match pair {
        EitherOrBoth::Both(current, observed) if current == observed => Ok(()),
        EitherOrBoth::Left(row) | EitherOrBoth::Right(row) | EitherOrBoth::Both(row, _) => Err(DnsError::Stale(row.observed.key.to_string())),
    })
}
