#[cfg(any(feature = "aws", feature = "google"))]
use core::convert::identity;
use std::collections::BTreeSet;

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
use futures::{Stream, TryStreamExt};
use futures::{StreamExt, stream};
#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use hickory_resolver::proto::rr::Name;
#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
use hickory_resolver::proto::rr::RData;
#[cfg(any(feature = "aws", feature = "google"))]
use itertools::Either;
#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
use itertools::EitherOrBoth;
use itertools::Itertools;
#[cfg(any(feature = "aws", feature = "google"))]
use serde::Deserialize;
#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use zirbana_accounts::Observation;
use zirbana_accounts::{CONCURRENT_READS, Operation, ProviderError, http::gather};

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use crate::changes::{Record, RecordChange};
use crate::errors::DnsError;
#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
use crate::records::RecordKey;
#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
use crate::records::RecordSet;
#[cfg(any(feature = "aws", feature = "google"))]
use crate::records::presentation::PresentationFormat;

// --- [TYPES] ---------------------------------------------------------------------------

#[cfg(any(feature = "aws", feature = "google"))]
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    pub(super) additions: usize,
    pub(super) deletions: usize,
    pub(super) records: usize,
    pub(super) bytes: usize,
}

#[cfg(any(feature = "aws", feature = "google"))]
impl Limits {
    pub(super) const UNLIMITED: Self = Self { additions: usize::MAX, deletions: usize::MAX, records: usize::MAX, bytes: usize::MAX };
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LISTING]

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(super) fn record_names(keys: &BTreeSet<RecordKey>) -> BTreeSet<&Name> { keys.iter().map(|key| &key.name).collect() }

#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
pub(super) async fn list_record_sets<T, Place, Rows>(
    places: Option<BTreeSet<Place>>,
    page: usize,
    whole: impl Stream<Item = Result<T, ProviderError>>,
    read: impl Fn(Place) -> Rows,
) -> Result<Vec<T>, ProviderError>
where
    Rows: Future<Output = Result<Vec<T>, ProviderError>>,
{
    let limit = places.as_ref().map_or(usize::MAX, |places| page * (places.len().saturating_sub(1) / CONCURRENT_READS));
    let records = whole.take(limit).try_collect::<Vec<_>>().await?;
    match places {
        Some(places) if records.len() == limit => stream::iter(places.into_iter().map(read).collect_vec()).buffered(CONCURRENT_READS).try_concat().await,
        _ => Ok(records),
    }
}

// --- [CHANGES]

pub(super) async fn submit_changes(names: impl IntoIterator<Item = impl IntoIterator<Item = impl Future<Output = Result<Option<Operation>, ProviderError>>>>) -> Result<Vec<Operation>, DnsError> {
    let answers = names.into_iter().map(|requests| gather(stream::iter(requests.into_iter().collect_vec()).buffered(1))).collect_vec();
    let (replies, failures): (Vec<_>, Vec<_>) = stream::iter(answers).buffered(CONCURRENT_READS).unzip().await;
    let changed = replies.iter().any(|batch| !batch.is_empty());
    let operations = replies.into_iter().flatten().flatten().collect();
    match failures.into_iter().flatten().min_by_key(ProviderError::is_rejected) {
        Some(source) if !changed => Err(source.into()),
        Some(source) => Err(DnsError::Partial { completed: Vec::new(), operations, source: Box::new(source.into()) }),
        None => Ok(operations),
    }
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "digitalocean", feature = "google"))]
pub(super) fn by_name<'plan, T>(rows: impl IntoIterator<Item = (&'plan Name, T)>) -> impl Iterator<Item = (&'plan Name, Vec<T>)> {
    rows.into_iter().into_group_map().into_iter().sorted_unstable_by_key(|(name, _)| *name)
}

#[cfg(any(feature = "aws", feature = "cloudflare", feature = "google"))]
pub(super) fn batch_by_name<'plan, T>(rows: impl IntoIterator<Item = (&'plan Name, T)>, fits: impl Fn(&[T], &[T]) -> bool) -> Result<impl Iterator<Item = Vec<T>>, DnsError> {
    let groups = by_name(rows)
        .map(|(name, group)| fits(&[], &group).then_some(group).ok_or_else(|| DnsError::refused(name, "the changes at this name exceed the provider's transaction limit")))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(groups.into_iter().coalesce(move |left, right| match (left, right) {
        (mut batch, group) if fits(&batch, &group) => {
            batch.extend(group);
            Ok(batch)
        }
        separate => Err(separate),
    }))
}

#[cfg(any(feature = "aws", feature = "google"))]
pub(super) fn record_set_batches<'plan>(
    changes: &'plan [RecordChange],
    previous: &'plan [Observation<Record>],
    form: PresentationFormat,
    limits: Limits,
) -> Result<impl Iterator<Item = (Vec<(&'plan RecordKey, u32, Vec<String>)>, Vec<(&'plan RecordKey, u32, Vec<String>)>)>, DnsError> {
    let replaced = previous.iter().filter_map(|row| Some((row.observed.value.as_ref()?, &row.observed.native)));
    let deletions = replaced.map(|(set, texts)| Ok(Either::Left((set.key(), set.seconds()?, Vec::<String>::deserialize(texts).map_err(DnsError::protocol("read the original record data"))?))));
    let additions = changes.iter().filter_map(|change| change.desired.as_ref()).map(|set| Ok(Either::Right((set.key(), set.seconds()?, set.values().iter().map(|value| form.write(value)).collect()))));
    let rows = deletions.chain(additions).map_ok(|row| (&row.as_ref().into_inner().0.name, row)).collect::<Result<Vec<_>, DnsError>>()?;
    let batches = batch_by_name(rows, move |batch, group| {
        let rows = batch.iter().chain(group);
        let additions = rows.clone().filter(|row| row.is_right()).count();
        let deletions = batch.len() + group.len() - additions;
        let texts = rows.map(|row| &row.as_ref().into_inner().2);
        additions <= limits.additions
            && deletions <= limits.deletions
            && texts.clone().map(Vec::len).sum::<usize>() <= limits.records
            && texts.flatten().map(String::len).sum::<usize>() <= limits.bytes
    })?;
    Ok(batches.map(|batch| batch.into_iter().partition_map(identity)))
}

#[cfg(any(feature = "cloudflare", feature = "digitalocean"))]
pub(super) fn individual_record_changes<'plan>(
    changes: &'plan [RecordChange],
    previous: &'plan [Observation<Record>],
) -> Vec<(&'plan Name, EitherOrBoth<&'plan Observation<Record>, (&'plan RecordSet, &'plan RData)>)> {
    let at_key = |change: &'plan RecordChange| {
        let is_kept = move |row: &Observation<Record>| row.observed.value.as_ref().is_some_and(|set| set.is_part_of(&change.desired));
        let data = |row: &'plan Observation<Record>| row.observed.value.as_ref().and_then(|set| set.values().first());
        let desired = change.desired.iter().flat_map(|set| set.values().iter().map(move |value| (set, value)));
        let rows = previous.iter().filter(|row| row.observed.key == change.key).sorted_by_key(|row| (data(row), !is_kept(row)));
        let (alike, single): (Vec<_>, Vec<_>) = rows.merge_join_by(desired, |row, (_, desired)| data(row).cmp(&Some(*desired))).partition(EitherOrBoth::is_both);
        let (spare, missing): (Vec<_>, Vec<_>) = single.into_iter().map(EitherOrBoth::left_and_right).unzip();
        let rewritten = alike.into_iter().filter(move |pair| pair.left().is_some_and(|row| !is_kept(row)));
        rewritten.chain(spare.into_iter().flatten().zip_longest(missing.into_iter().flatten())).map(move |pair| (&change.key.name, pair))
    };
    changes.iter().flat_map(at_key).collect()
}
