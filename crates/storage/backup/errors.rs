use std::error::Report;
use std::io;

use itertools::Itertools;
use uuid::Uuid;
use zirbana_object_storage::StorageError;

use crate::archives::Subject;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum RepositoryError {
    #[error("the archive for `{subject}` ({id}) is missing or incomplete")]
    Missing { subject: Subject, id: Uuid },
    #[error("could not read the metadata of archive `{key}`")]
    Metadata { key: String, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("could not write the archive metadata")]
    Encode(#[from] serde_json::Error),
    #[error("{}", _0.iter().format_with("\n", |failure, out| out(&Report::new(failure))))]
    Retention(Vec<StorageError>),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    File(#[from] io::Error),
}
