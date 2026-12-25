use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use tokio::task_local;

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

task_local! {
    static LOOKS: Mutex<BTreeMap<String, Option<(Provider, Arc<ProviderError>)>>>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn look_once<T>(work: impl Future<Output = T>) -> T { LOOKS.scope(Mutex::default(), work).await }

pub(crate) fn look(host: &str) -> Option<Result<(), ProviderError>> {
    let found = LOOKS.try_with(|looks| looks.lock().get(host).cloned()).unwrap_or(Some(None))?;
    Some(found.map_or(Ok(()), |(provider, source)| Err(ProviderError::Unreachable { provider, source })))
}

pub(crate) fn reached(host: &str) { settle(host, None) }

pub(crate) fn unreached(provider: Provider, host: &str, failure: ProviderError) -> ProviderError {
    match look(host) {
        Some(earlier) => earlier.err().unwrap_or(failure),
        None => {
            let source = Arc::new(failure);
            settle(host, Some((provider, Arc::clone(&source))));
            ProviderError::Unreachable { provider, source }
        }
    }
}

fn settle(host: &str, found: Option<(Provider, Arc<ProviderError>)>) {
    LOOKS.try_with(|looks| _ = looks.lock().entry(host.to_owned()).or_insert(found)).unwrap_or_default();
}
