use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana_accounts::{Limits, Observation, Operation, ProviderError, http::gather};

use super::{Zone, ZoneProvider, check_removal};
use crate::errors::DnsError;
use crate::name_servers::resolver;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn submit_changes(
    limits: Limits,
    names: impl IntoIterator<Item = impl IntoIterator<Item = impl Future<Output = Result<Option<Operation>, ProviderError>>>>,
) -> Result<Vec<Operation>, DnsError> {
    let answers = names.into_iter().map(|requests| gather(stream::iter(requests.into_iter().collect_vec()).buffered(1))).collect_vec();
    let (replies, failures): (Vec<_>, Vec<_>) = stream::iter(answers).buffered(limits.concurrency.get()).unzip().await;
    let changed = replies.iter().any(|batch| !batch.is_empty());
    let operations = replies.into_iter().flatten().flatten().collect();
    match failures.into_iter().flatten().min_by_key(ProviderError::is_rejected) {
        Some(source) if !changed => Err(source.into()),
        Some(source) => Err(DnsError::Partial { completed: Vec::new(), operations, source: Box::new(source.into()) }),
        None => Ok(operations),
    }
}

pub(super) async fn check_unused(provider: &dyn ZoneProvider, zone: &Observation<Zone>) -> Result<(), ProviderError> {
    let checked = async { check_removal(provider, zone, &resolver()?).await };
    checked.await.map_err(|error| match error {
        DnsError::Provider(source) => source,
        error => ProviderError::sdk(provider.provider(), "read what the zone serves")(error),
    })
}
