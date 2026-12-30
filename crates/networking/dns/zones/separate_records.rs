use std::collections::BTreeSet;

use hickory_resolver::proto::rr::RData;
use itertools::{EitherOrBoth, Itertools};
use zirbana_accounts::Observation;

use super::{Record, bare_name};
use crate::records::{RecordChange, RecordKey, RecordSet};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn single_name(keys: Option<&BTreeSet<RecordKey>>) -> Option<String> { keys?.iter().map(|key| &key.name).dedup().exactly_one().ok().map(bare_name) }

pub(super) fn row_changes<'plan>(
    changes: &'plan [RecordChange],
    previous: &'plan [Observation<Record>],
) -> impl Iterator<Item = (&'plan RecordKey, EitherOrBoth<&'plan Observation<Record>, (&'plan RecordSet, &'plan RData)>)> {
    changes.iter().flat_map(move |change| {
        let is_kept = move |row: &Observation<Record>| row.observed.content.set().is_some_and(|set| set.is_part_of(&change.desired));
        let data = |row: &'plan Observation<Record>| row.observed.content.set().and_then(|set| set.values().first());
        let desired = change.desired.iter().flat_map(|set| set.values().iter().map(move |value| (set, value)));
        let rows = previous.iter().filter(|row| row.observed.key == change.key).sorted_by_key(|row| (data(row), !is_kept(row)));
        let (alike, single): (Vec<_>, Vec<_>) = rows.merge_join_by(desired, |row, (_, desired)| data(row).cmp(&Some(*desired))).partition(EitherOrBoth::is_both);
        let (spare, missing): (Vec<_>, Vec<_>) = single.into_iter().map(EitherOrBoth::left_and_right).unzip();
        let rewritten = alike.into_iter().filter(move |pair| pair.left().is_some_and(|row| !is_kept(row)));
        rewritten.chain(spare.into_iter().flatten().zip_longest(missing.into_iter().flatten())).map(move |pair| (&change.key, pair))
    })
}
