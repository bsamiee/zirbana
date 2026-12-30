use std::collections::BTreeSet;

use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use zirbana_accounts::{Limits, ProviderError};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn list_record_sets<T, Place, Rows>(
    limits: Limits,
    places: Option<BTreeSet<Place>>,
    page: usize,
    whole: impl Stream<Item = Result<T, ProviderError>>,
    read: impl Fn(Place) -> Rows,
) -> Result<Vec<T>, ProviderError>
where
    Rows: Future<Output = Result<Vec<T>, ProviderError>>,
{
    let limit = places.as_ref().map_or(usize::MAX, |places| page * (places.len().saturating_sub(1) / limits.concurrency));
    let records = whole.take(limit).try_collect::<Vec<_>>().await?;
    match places {
        Some(places) if records.len() == limit => stream::iter(places.into_iter().map(read).collect_vec()).buffered(limits.concurrency.get()).try_concat().await,
        _ => Ok(records),
    }
}
