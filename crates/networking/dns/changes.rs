use core::{cmp::Ordering, iter};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{Either, EitherOrBoth, Itertools};
use uuid::Uuid;
use zirbana_accounts::{Observation, Operation};

use crate::capabilities::{Capabilities, RequestLimits, Unsupported};
use crate::errors::DnsError;
use crate::name_servers::Answer;
use crate::propagation::{Expectation, Propagation};
use crate::publications::{Ownership, Publication, Stage};
use crate::records::{RecordKey, RecordSet, Ttl};
use crate::zones::{Record, ZoneClient};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordChange {
    pub key: RecordKey,
    pub previous: Vec<Observation<Record>>,
    pub desired: Option<RecordSet>,
}

impl RecordChange {
    fn writes<'plan>(&'plan self, capabilities: &Capabilities) -> impl Iterator<Item = Write<'plan>> {
        let values = |row: &'plan Observation<Record>| row.observed.content.set().map(RecordSet::values);
        let is_kept = |row: &Observation<Record>| row.observed.content.set().is_some_and(|set| set.is_part_of(&self.desired));
        let rows = self.previous.iter().sorted_by_key(|row| (values(row), !is_kept(row)));
        let desired = self.desired.iter().flat_map(|set| if capabilities.separate_records { set.separated().collect() } else { vec![set.clone()] });
        let (alike, single): (Vec<_>, Vec<_>) = rows.merge_join_by(desired, |row, set| values(row).cmp(&Some(set.values()))).partition(EitherOrBoth::is_both);
        let (spare, missing): (Vec<_>, Vec<_>) = single.into_iter().map(EitherOrBoth::left_and_right).unzip();
        let rewritten = alike.into_iter().filter(|pair| pair.as_ref().left().is_some_and(|row| !is_kept(row))).collect_vec();
        rewritten.into_iter().chain(spare.into_iter().flatten().zip_longest(missing.into_iter().flatten())).map(move |pair| {
            let (current, desired) = pair.left_and_right();
            Write { key: &self.key, current, desired }
        })
    }
}

#[derive(Debug, Clone)]
pub struct Write<'plan> {
    pub key: &'plan RecordKey,
    pub current: Option<&'plan Observation<Record>>,
    pub desired: Option<RecordSet>,
}

impl RequestLimits {
    fn after(self, writes: &[Write<'_>]) -> Option<Self> {
        writes.iter().try_fold(self, |left, Write { current, desired, .. }| {
            let sets = current.and_then(|row| row.observed.content.set()).into_iter().chain(desired);
            let lengths = sets.flat_map(RecordSet::zone_values).map(|value| value.chars().count()).collect_vec();
            Some(Self {
                additions: left.additions.checked_sub(desired.iter().len())?,
                deletions: left.deletions.checked_sub(current.iter().len())?,
                values: left.values.checked_sub(lengths.len())?,
                characters: left.characters.checked_sub(lengths.iter().sum())?,
            })
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ZoneClient {
    // --- [COMPARISON]

    pub async fn record_sets(&self, records: &[RecordSet]) -> Result<BTreeMap<RecordKey, Result<Vec<RecordSet>, DnsError>>, DnsError> {
        if self.provider.is_none() {
            return self.served_record_sets(records).await;
        }
        let requested = records.iter().map(RecordSet::key).cloned().collect::<BTreeSet<_>>();
        let rows = self.records(Some(&requested)).await?;
        let read = |key: RecordKey| {
            let sets = rows.iter().filter(|row| row.observed.key == key).map(|row| row.observed.set()).collect::<Result<Vec<_>, _>>();
            (key, sets.map(RecordSet::by_ttl))
        };
        Ok(rows.iter().map(|row| row.observed.key.clone()).chain(requested).map(read).collect())
    }

    async fn served_record_sets(&self, records: &[RecordSet]) -> Result<BTreeMap<RecordKey, Result<Vec<RecordSet>, DnsError>>, DnsError> {
        let proofs = self.propagation(records.iter().cloned().map(Expectation::Published).collect()).await?;
        let read = |proof: &Propagation, records: &RecordSet| {
            let key = records.key();
            match proof.answers.agreed() {
                _ if proof.is_proven() => Ok(vec![records.clone()]),
                Ok(Answer::Served { ttl, values }) => {
                    let ttl = records.ttl().seconds().map_or(Ttl::Automatic, |_| Ttl::Seconds(*ttl));
                    Ok(vec![RecordSet::new(key.name.clone(), ttl, values.iter().cloned())?])
                }
                Ok(Answer::Absent(_)) => Ok(Vec::new()),
                Ok(answer @ (Answer::Flattened { .. } | Answer::Unusable(_) | Answer::Silent(_))) => Err(DnsError::protocol(format_args!("read {key}"))(answer.to_string())),
                Err(reason) => Err(DnsError::protocol(format_args!("read {key}"))(reason)),
            }
        };
        Ok(proofs.iter().zip(records).map(|(proof, records)| (records.key().clone(), read(proof, records))).collect())
    }

    pub async fn changes(&self, publication: &Publication) -> Result<Vec<RecordChange>, DnsError> { self.compared(&self.opened(publication.clone())?).await }

    pub(crate) async fn compared(&self, publication: &Publication) -> Result<Vec<RecordChange>, DnsError> {
        let publication = &self.written(publication.clone());
        let repeated = publication.records.iter().map(RecordSet::key).duplicates().next();
        repeated.map_or(Ok(()), |key| Err(DnsError::refused(key, "it occurs more than once")))?;
        publication.records.iter().try_for_each(|set| self.check(set))?;
        if self.provider.is_none() {
            return Ok(Vec::new());
        }
        let keys = publication.sets().into_iter().map(RecordSet::key).cloned().collect::<BTreeSet<_>>();
        let (capabilities, rows) = (self.capabilities(), self.records(Some(&keys)).await?);
        check_conflicts(&capabilities, &self.zone.observed.apex()?, publication, &keys, &rows)?;
        keys.into_iter().filter_map(|key| changed(publication, &capabilities, key, &rows).transpose()).collect()
    }

    pub(crate) fn unsupported(&self, capabilities: &Capabilities, changes: &[RecordChange]) -> Vec<DnsError> {
        let single = changes.iter().filter_map(|change| self.check_set(self.provider.as_deref(), capabilities, change.desired.as_ref()?).err());
        let limits = capabilities.transaction.filter(|_| !capabilities.separate_records);
        let oversized = limits.into_iter().flat_map(|limits| by_name(changes, capabilities).into_iter().filter(move |writes| limits.after(writes).is_none()));
        let oversized = oversized.filter_map(|writes| writes.iter().map(|write| write.key).min().map(|key| DnsError::unsupported(key)(Unsupported::Request)));
        single.chain(oversized).collect()
    }

    // --- [WRITING]

    pub(crate) async fn write(&self, publication: &Publication) -> Result<Option<Operation>, DnsError> {
        let changes = self.compared(publication).await?;
        if changes.is_empty() || publication.stage == Stage::Unsent {
            return Ok(changes.is_empty().then(Operation::default));
        }
        let failure = match self.send(&changes, Some(publication.owner)).await {
            Ok(operation) => return Ok(Some(operation)),
            Err(failure) => failure,
        };
        match (self.compared(publication).await, failure) {
            (Ok(left), _) if left.is_empty() => Ok(Some(Operation::default())),
            (Ok(left), failure) if left == changes => Err(failure),
            (Ok(_), failure) if failure.is_rejected() => Ok(None),
            (Ok(left), failure) => {
                let completed = changes.iter().map(|change| &change.key).filter(|key| !left.iter().any(|open| open.key == **key)).cloned().collect();
                let source = if let DnsError::Partial { source, .. } = failure { source } else { Box::new(failure) };
                Err(DnsError::Partial { completed, source })
            }
            (Err(refusal @ DnsError::Refused { .. }), failure) if failure.is_rejected() => Err(refusal),
            (Err(_), failure) => Err(failure),
        }
    }

    pub async fn send(&self, changes: &[RecordChange], owner: Option<Uuid>) -> Result<Operation, DnsError> {
        let provider = self.managed()?;
        let capabilities = provider.current_capabilities().await?;
        self.unsupported(&capabilities, changes).into_iter().next().map_or(Ok(()), Err)?;
        let names = by_name(changes, &capabilities);
        let requests = match capabilities.transaction {
            Some(limits) => vec![batches(names, limits)],
            None => names.into_iter().map(|writes| writes.into_iter().map(|write| vec![write]).collect()).collect(),
        };
        let sending = requests.into_iter().map(async |requests| {
            let mut accepted = Vec::new();
            let sent = stream::iter(requests).then(async |writes| provider.send(&self.zone, &writes, owner).await);
            let failure = sent.map_ok(|operation| accepted.push(operation)).try_collect::<()>().await.err();
            (accepted, failure)
        });
        let (accepted, failures): (Vec<_>, Vec<_>) = stream::iter(sending.collect_vec()).buffered(provider.limits().concurrency.get()).unzip().await;
        match failures.into_iter().flatten().min_by_key(DnsError::is_rejected) {
            None => Ok(accepted.into_iter().flatten().collect()),
            Some(failure) if accepted.iter().all(Vec::is_empty) => Err(failure),
            Some(failure) => Err(DnsError::Partial { completed: Vec::new(), source: Box::new(failure) }),
        }
    }
}

// --- [COMPARISON]

fn changed(publication: &Publication, capabilities: &Capabilities, key: RecordKey, rows: &[Observation<Record>]) -> Result<Option<RecordChange>, DnsError> {
    let shares_values = publication.ownership == Ownership::Values && key.kind != RecordType::CNAME;
    let shares_sets = shares_values && !capabilities.separate_records;
    let names_us = capabilities.names_owner(key.kind) && !shares_sets;
    let identity = |(ttl, value)| (if shares_values { Ttl::Automatic } else { ttl }, value);
    let known = [Some(&publication.records), publication.attempted.as_ref(), Some(&publication.former)];
    let [desired, sent, former] = known.map(|sets| sets.into_iter().flatten().filter(|set| *set.key() == key).flat_map(RecordSet::rows).map(identity).collect::<BTreeSet<_>>());
    let is_own = |row: &Observation<Record>, value: &(Ttl, &RData)| match row.owner {
        Some(_) if row.is_owned_by(publication.owner) => [&desired, &sent, &former].iter().any(|known| known.contains(value)),
        Some(_) if !shares_sets => false,
        Some(_) | None => former.contains(value) || !names_us && sent.contains(value),
    };
    let rows = rows.iter().filter(|row| row.observed.key == key).map(|row| Ok((row, row.observed.set()?))).collect::<Result<Vec<_>, DnsError>>()?;
    let held = rows.iter().flat_map(|&(row, set)| set.rows().map(move |value| (row, identity(value))));
    let (own, others): (BTreeSet<_>, BTreeSet<_>) = held.partition_map(|(row, value)| if is_own(row, &value) { Either::Left(value) } else { Either::Right(value) });

    let is_refused = if shares_values {
        !others.is_disjoint(&desired)
    } else {
        let is_whole = publication.former.iter().any(|set| *set.key() == key && set.rows().all(|value| own.contains(&value)));
        let is_edited = publication.attempted.is_none() && own != desired && !own.is_empty() && !desired.is_empty() && !is_whole;
        let is_known = |(_, value): &(Ttl, &RData)| iter::chain(&desired, &sent).chain(&former).any(|(_, known)| known == value);
        is_edited || !(others.is_empty() || capabilities.separate_records && desired.is_empty() && !others.iter().any(is_known))
    };
    (!is_refused).ok_or_else(|| DnsError::refused(&key, "another owner holds it or changed it"))?;
    if own == desired {
        return Ok(None);
    }
    let previous = rows.iter().filter(|(row, set)| !capabilities.separate_records || set.rows().any(|value| is_own(row, &identity(value)))).map(|(row, _)| (*row).clone()).collect();
    let joined = rows.first().filter(|_| shares_sets).map(|(_, set)| set.with_values(others.iter().chain(&desired).map(|(_, value)| (*value).clone()).collect()));
    let whole = joined.unwrap_or_else(|| publication.records.iter().find(|set| *set.key() == key).cloned());
    Ok(Some(RecordChange { key, previous, desired: whole }))
}

fn check_conflicts(capabilities: &Capabilities, apex: &Name, publication: &Publication, keys: &BTreeSet<RecordKey>, rows: &[Observation<Record>]) -> Result<(), DnsError> {
    let desired = publication.records.iter().map(|set| (set.key(), Some(set)));
    let others = rows.iter().map(|row| (&row.observed.key, row.observed.content.set())).filter(|(key, _)| !keys.contains(*key));
    let excludes = |(alias, set): (&RecordKey, Option<&RecordSet>), other: &RecordKey| {
        let is_flattened = capabilities.flattens_cnames && alias.name == *apex || set.is_some_and(RecordSet::is_proxied);
        alias.kind == RecordType::CNAME && other.kind != RecordType::CNAME && (!is_flattened || other.kind.is_ip_addr())
    };
    let pairs = desired.clone().cartesian_product(desired.chain(others).collect_vec()).filter(|((key, _), (other, _))| key.name == other.name);
    let conflicts = pairs.filter_map(|((key, set), (other, beside))| {
        let is_split = capabilities.proxies && key.kind.is_ip_addr() && other.kind.is_ip_addr() && set.map(RecordSet::is_proxied) != beside.map(RecordSet::is_proxied);
        let excluded = (excludes((key, set), other) || excludes((other, beside), key)).then_some("a CNAME leaves no room for other records of its name");
        let reason = excluded.or_else(|| is_split.then_some("the proxy applies to both address families at this name"))?;
        Some(Err(DnsError::refused(format_args!("{key} beside {other}"), reason)))
    });
    conflicts.collect()
}

// --- [REQUESTS]

fn by_name<'plan>(changes: &'plan [RecordChange], capabilities: &Capabilities) -> Vec<Vec<Write<'plan>>> {
    let names = changes.iter().flat_map(|change| change.writes(capabilities)).into_group_map_by(|write| &write.key.name);
    let ordered = names.into_iter().map(|(name, writes)| {
        let has_alias = writes.iter().any(|write| write.desired.is_some() && write.key.kind == RecordType::CNAME);
        let shortest = writes.iter().filter_map(|write| write.desired.as_ref()?.ttl().seconds()).min();
        let order = |write: &Write<'_>| match write.desired {
            Some(_) => Ordering::Equal,
            None if has_alias || write.key.kind == RecordType::CNAME => Ordering::Less,
            None => Ordering::Greater,
        };
        ((shortest.unwrap_or(u32::MAX), name), writes.into_iter().sorted_by_key(order).collect_vec())
    });
    ordered.sorted_unstable_by(|(left, _), (right, _)| left.cmp(right)).map(|(_, writes)| writes).collect()
}

fn batches(mut names: Vec<Vec<Write<'_>>>, limits: RequestLimits) -> Vec<Vec<Write<'_>>> {
    let batches = iter::from_fn(|| {
        let fitting = names.iter().scan(limits, |left, writes| {
            *left = left.after(writes)?;
            Some(())
        });
        let count = fitting.count().max(1);
        (!names.is_empty()).then(|| names.drain(..count).flatten().collect())
    });
    batches.collect()
}
