use core::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use tokio::task_local;

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [VALUES] --------------------------------------------------------------------------

task_local! {
    static LOOKS: RefCell<BTreeMap<String, Result<(), (Provider, Arc<ProviderError>)>>>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn look_once<T>(work: impl Future<Output = T>) -> T { LOOKS.scope(RefCell::default(), work).await }

pub(crate) fn look(host: &str) -> Option<Result<(), ProviderError>> {
    let found = LOOKS.try_with(|looks| looks.borrow().get(host).cloned()).unwrap_or(Some(Ok(())))?;
    Some(found.map_err(|(provider, source)| ProviderError::Unreachable { provider, source }))
}

pub(crate) fn reached(host: &str) { settle(host, Ok(())); }

pub(crate) fn unreached(provider: Provider, host: &str, failure: ProviderError) -> ProviderError {
    match look(host) {
        Some(Err(earlier)) => earlier,
        Some(Ok(())) => failure,
        None => {
            let source = Arc::new(failure);
            settle(host, Err((provider, Arc::clone(&source))));
            ProviderError::Unreachable { provider, source }
        }
    }
}

fn settle(host: &str, found: Result<(), (Provider, Arc<ProviderError>)>) { LOOKS.try_with(|looks| drop(looks.borrow_mut().insert(host.to_owned(), found))).unwrap_or_default(); }
