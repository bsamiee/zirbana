use zirbana_accounts::{Provider, ProviderError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum SecretStoreError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("{provider} has no {scope}")]
    Missing { provider: Provider, scope: String },
    #[error("{provider} answered for {actual} where {expected} was requested")]
    OtherScope { provider: Provider, expected: String, actual: String },
}
