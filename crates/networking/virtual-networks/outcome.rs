use zirbana_accounts::Operation;
#[cfg(feature = "azure")]
use zirbana_accounts::{Provider, ProviderError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Outcome<T> {
    Ready(T),
    Pending { resource: String, operation: Operation },
}

#[cfg(feature = "azure")]
impl<T> Outcome<T> {
    pub(crate) async fn of(provider: Provider, resource: &str, operation: Option<Operation>, read: impl AsyncFnOnce() -> Result<Option<T>, ProviderError>) -> Result<Self, ProviderError> {
        match operation {
            Some(operation) => Ok(Self::Pending { resource: resource.to_owned(), operation }),
            None => read().await.and_then(|found| found.ok_or_else(|| ProviderError::incomplete(provider, resource))).map(Self::Ready).map_err(ProviderError::unconfirmed),
        }
    }
}
