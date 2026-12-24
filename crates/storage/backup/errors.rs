use std::io;

use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::Subject;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum RepositoryError {
    #[error("the archive for `{subject}` ({id}) is missing or incomplete")]
    Missing { subject: Subject, id: Uuid },
    #[error("the archive for `{subject}` ({id}) already holds different content or metadata")]
    Conflict { subject: Subject, id: Uuid },
    #[error("cannot read or write the metadata of archive `{key}`")]
    Metadata { key: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] ProviderError),
}
