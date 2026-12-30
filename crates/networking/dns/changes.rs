use core::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation};

use crate::capabilities::Capabilities;
use crate::errors::DnsError;
use crate::name_servers::Answer;
use crate::propagation::{Expectation, Propagation};
use crate::publications::{Ownership, Publication};
use crate::records::{RecordChange, RecordKey, RecordSet, Ttl, merge_record_sets};
use crate::zones::{Record, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Plan {
    rows: Vec<Observation<Record>>,
    pub(crate) changes: Vec<RecordChange>,
}

impl Plan {
    fn replaced(&self) -> Vec<Observation<Record>> {
        let previous = self.changes.iter().flat_map(|change| &change.previous);
        self.rows.iter().filter(|row| row.observed.set().is_ok_and(|set| set.is_part_of(previous.clone()))).cloned().collect()
    }

    fn completed(&self, left: &Self) -> Vec<RecordKey> { self.changes.iter().map(|change| &change.key).filter(|key| !left.changes.iter().any(|open| open.key == **key)).cloned().collect() }
}

pub(crate) enum Writing {
    Accepted(Vec<Operation>),
    Overtaken,
}

struct Claim<'zone> {
    key: RecordKey,
    former: Vec<RecordSet>,
    attempted: Vec<RecordSet>,
    desired: Option<&'zone RecordSet>,
    owner: Uuid,
    is_sent: bool,
    is_marked: bool,
    separate_records: bool,
    rows: Vec<(&'zone Observation<Record>, &'zone RecordSet)>,
}

impl Claim<'_> {
    fn is_free(&self, row: &Observation<Record>) -> bool { row.owner.is_none() || row.is_owned_by(self.owner) }

    fn is_written(&self, row: &Observation<Record>) -> bool { row.is_owned_by(self.owner) || self.is_sent && !self.is_marked }

    fn requested(&self) -> impl Iterator<Item = &RecordSet> { self.attempted.iter().chain(self.desired) }

    fn change_set(&self) -> Result<Option<RecordChange>, DnsError> {
        let former = merge_record_sets(&self.former);
        let is_own = |(row, set): &(&Observation<Record>, &RecordSet)| self.is_free(row) && (set.is_part_of(&former) || self.is_written(row) && set.is_part_of(self.requested()));
        let (own, others): (Vec<_>, Vec<_>) = self.rows.iter().copied().partition(is_own);
        let current = merge_record_sets(own.into_iter().map(|(_, set)| set));
        let is_undisturbed = self.is_sent || self.desired.is_none() || current.is_empty() || self.former.iter().any(|set| set.is_part_of(&current)) || current.iter().eq(self.desired);
        let is_apart = |set: &RecordSet| self.former.iter().chain(&self.attempted).all(|own| own.values().is_disjoint(set.values()));
        let is_alone = others.is_empty() || self.separate_records && self.desired.is_none() && others.into_iter().all(|(_, set)| is_apart(set));
        (is_undisturbed && is_alone).ok_or_else(|| self.foreign())?;
        Ok(current.iter().ne(self.desired).then(|| RecordChange { key: self.key.clone(), previous: current, desired: self.desired.cloned() }))
    }

    fn change_values(&self) -> Result<Option<RecordChange>, DnsError> {
        let union = |sets: &[RecordSet]| sets.iter().flat_map(RecordSet::values).cloned().collect::<BTreeSet<_>>();
        let desired = self.desired.map(RecordSet::values).cloned().unwrap_or_default();
        let (former, requested) = (union(&self.former), &union(&self.attempted) | &desired);
        let is_taken = self.rows.iter().any(|(row, set)| !self.is_written(row) && set.values().intersection(&desired).any(|value| !former.contains(value)));
        (!is_taken).ok_or_else(|| self.foreign())?;
        let is_own = |row: &Observation<Record>, set: &RecordSet| self.is_free(row) && !set.values().is_disjoint(&former) || self.is_written(row) && !set.values().is_disjoint(&requested);
        let is_rewritten = |(row, set): &&(&Observation<Record>, &RecordSet)| !self.separate_records || is_own(row, set);
        let previous = merge_record_sets(self.rows.iter().filter(is_rewritten).map(|(_, set)| *set));
        let current = previous.iter().flat_map(RecordSet::values).cloned().collect::<BTreeSet<RData>>();
        let values = &(&(&current - &former) - &requested) | &desired;
        let is_due = current != values;
        let desired = match previous.first() {
            Some(set) if !self.separate_records => set.with_values(values),
            _ => self.desired.cloned(),
        };
        Ok(is_due.then(|| RecordChange { key: self.key.clone(), previous, desired }))
    }

    fn foreign(&self) -> DnsError { DnsError::refused(&self.key, "another owner holds it or changed it") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    pub async fn record_sets(&self, records: &[RecordSet]) -> Result<BTreeMap<RecordKey, Result<Vec<RecordSet>, DnsError>>, DnsError> {
        if self.provider.is_none() {
            return self.served_record_sets(records).await;
        }
        let keys = records.iter().flat_map(|record| record.key().related()).collect::<BTreeSet<_>>();
        let rows = self.records(Some(&keys)).await?;
        let read = |key: RecordKey| {
            let sets = rows.iter().filter(|row| row.observed.key == key).map(|row| row.observed.set()).collect::<Result<Vec<_>, _>>();
            (key, sets.map(merge_record_sets))
        };
        Ok(keys.into_iter().map(read).collect())
    }

    async fn served_record_sets(&self, records: &[RecordSet]) -> Result<BTreeMap<RecordKey, Result<Vec<RecordSet>, DnsError>>, DnsError> {
        let proofs = self.propagation(records.iter().cloned().map(Expectation::Published).collect()).await?;
        let read = |proof: &Propagation, records: &RecordSet| {
            let key = records.key();
            match proof.answers.agreed().map_err(DnsError::protocol(format_args!("read {key}")))? {
                Answer::Served { ttl, values } => {
                    let ttl = records.ttl().seconds().map_or(Ttl::Automatic, |_| Ttl::Seconds(*ttl));
                    Ok(vec![RecordSet::new(key.name.clone(), ttl, values.iter().cloned())?])
                }
                Answer::Absent(_) => Ok(Vec::new()),
                answer => Err(DnsError::protocol(format_args!("read {key}"))(answer.to_string())),
            }
        };
        Ok(proofs.iter().zip(records).map(|(proof, records)| (records.key().clone(), read(proof, records))).collect())
    }

    pub async fn changes(&self, publication: &Publication) -> Result<Vec<RecordChange>, DnsError> { self.plan(publication).await.map(|plan| plan.changes) }

    pub(crate) fn serves(&self, publication: &Publication) -> Result<(), DnsError> {
        self.is(&publication.zone).ok_or_else(|| DnsError::refused(&publication.zone.observed, "the publication belongs to another zone than the opened one"))
    }

    pub(crate) async fn plan(&self, publication: &Publication) -> Result<Plan, DnsError> {
        self.serves(publication)?;
        let repeated = publication.records.iter().map(RecordSet::key).duplicates().next();
        repeated.map_or(Ok(()), |key| Err(DnsError::refused(key, "it occurs more than once")))?;
        publication.records.iter().try_for_each(|set| self.check(set))?;
        if self.provider.is_none() {
            return Ok(Plan::default());
        }
        let (keys, capabilities, (former, attempted)) = (publication.keys(), self.capabilities(), publication.predecessors());
        let rows = self.records(Some(&keys)).await?;
        check_conflicts(capabilities, &self.zone.observed.apex()?, publication, &keys, &rows)?;
        let left = keys.into_iter().filter_map(|key| {
            let own = rows.iter().filter(|row| row.observed.key == key).map(|row| Ok((row, row.observed.set()?))).collect::<Result<Vec<_>, DnsError>>();
            let at_key = |sets: &BTreeSet<RecordSet>| sets.iter().filter(|set| *set.key() == key).cloned().collect_vec();
            let shares_values = publication.ownership == Ownership::Values && key.kind != RecordType::CNAME;
            let claim = |rows| Claim {
                key: key.clone(),
                former: at_key(former),
                attempted: attempted.map_or_default(|sets| merge_record_sets(&at_key(sets))),
                desired: publication.records.iter().find(|set| *set.key() == key),
                owner: publication.owner,
                is_sent: publication.is_sent(),
                is_marked: capabilities.marked_types.contains(&key.kind) && (capabilities.separate_records || !shares_values),
                separate_records: capabilities.separate_records,
                rows,
            };
            let change = own.map(claim).and_then(|claim| if shares_values { claim.change_values() } else { claim.change_set() });
            change.transpose()
        });
        let changes = in_write_order(&left.collect::<Result<Vec<_>, _>>()?);
        Ok(Plan { rows, changes })
    }

    pub(crate) async fn write(&self, publication: &Publication, plan: &Plan) -> Result<Writing, DnsError> {
        let failure = match self.managed()?.change(&self.zone, &plan.changes, &plan.replaced(), Some(publication.owner)).await {
            Ok(receipts) => return Ok(Writing::Accepted(receipts)),
            Err(failure) => failure,
        };
        match (self.plan(publication).await, failure) {
            (Ok(left), DnsError::Partial { operations, .. }) if left.changes.is_empty() => Ok(Writing::Accepted(operations)),
            (Ok(left), _) if left.changes.is_empty() => Ok(Writing::Accepted(Vec::new())),
            (Ok(left), failure) if left.changes == plan.changes => Err(failure),
            (Ok(_), failure) if failure.is_rejected() => Ok(Writing::Overtaken),
            (Ok(left), DnsError::Partial { operations, source, .. }) => Err(DnsError::Partial { completed: plan.completed(&left), operations, source }),
            (Ok(left), failure) => Err(DnsError::Partial { completed: plan.completed(&left), operations: Vec::new(), source: Box::new(failure) }),
            (Err(refusal @ DnsError::Refused { .. }), failure) if failure.is_rejected() => Err(refusal),
            (Err(_), failure) => Err(failure),
        }
    }
}

fn check_conflicts(capabilities: Capabilities, apex: &Name, publication: &Publication, keys: &BTreeSet<RecordKey>, rows: &[Observation<Record>]) -> Result<(), DnsError> {
    let mut desired = publication.records.iter().map(|set| (set.key(), Some(set)));
    let others = rows.iter().map(|row| (&row.observed.key, row.observed.content.set())).filter(|(key, _)| !keys.contains(*key));
    let by_name = desired.clone().chain(others).into_group_map_by(|(key, _)| &key.name);
    let conflicts = |(alias, set): (&RecordKey, Option<&RecordSet>), other: &RecordKey| {
        let is_flattened = capabilities.flattens_cnames && alias.name == *apex || set.is_some_and(RecordSet::is_proxied);
        alias.kind == RecordType::CNAME && other.kind != RecordType::CNAME && (!is_flattened || matches!(other.kind, RecordType::A | RecordType::AAAA))
    };
    desired.try_for_each(|(key, value)| {
        by_name.get(&key.name).into_iter().flatten().try_for_each(|&(other, set)| {
            let subject = format_args!("{key} beside {other}");
            match (key.kind, other.kind) {
                _ if conflicts((key, value), other) || conflicts((other, set), key) => Err(DnsError::refused(subject, "a CNAME leaves no room for other records of its name")),
                (kind, beside) if capabilities.proxies && kind.is_ip_addr() && beside.is_ip_addr() && value.map(RecordSet::is_proxied) != set.map(RecordSet::is_proxied) =>
                    Err(DnsError::refused(subject, "the proxy applies to both address families at this name")),
                _ => Ok(()),
            }
        })
    })
}

pub(crate) fn in_write_order(changes: &[RecordChange]) -> Vec<RecordChange> {
    let order = |change: &&RecordChange| {
        let needs_room = |other: &RecordChange| other.desired.is_some() && other.key.name == change.key.name && [other.key.kind, change.key.kind].contains(&RecordType::CNAME);
        match change.desired {
            Some(_) => Ordering::Equal,
            None if changes.iter().any(needs_room) => Ordering::Less,
            None => Ordering::Greater,
        }
    };
    changes.iter().sorted_by_key(order).cloned().collect()
}
