use core::error::Error;
use std::io;

use uuid::Uuid;
use zirbana_object_storage::StorageError;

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
    #[error("archive recovery failed ({upload})")]
    Recovery { upload: Box<StorageError>, source: Box<dyn Error + Send + Sync> },
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] StorageError),
}
