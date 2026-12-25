use std::error::Report;
use std::io;

use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::ProviderError;

use crate::archives::{Archive, Subject, Unread};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RepositoryError {
    #[error("the archive for `{subject}` ({id}) is missing")]
    Missing { subject: Subject, id: Uuid },
    #[error("the archive for `{subject}` ({id}) already holds other contents, another capture time or another description")]
    Conflict { subject: Subject, id: Uuid },
    #[error("the archive for `{subject}` ({id}) is damaged. Its contents have SHA-256 {found}, and {expected} was saved")]
    Damaged { subject: Subject, id: Uuid, expected: String, found: String },
    #[error("cannot read or write the description of the archive for `{subject}` ({id})")]
    Description { subject: Subject, id: Uuid, source: serde_path_to_error::Error<serde_json::Error> },
    #[error(
        "{}",
        .left.iter().format_with("; ", |(subject, id, source), entry| entry(&format_args!("cannot remove the archive or upload for `{subject}` ({id}): {}", Report::new(source)))))]
    Unremoved { removed: Vec<Archive>, left: Vec<(Subject, Uuid, ProviderError)>, unread: Vec<Unread> },
    #[error(transparent)]
    Unread(Box<Unread>),
    #[error(transparent)]
    Source(#[from] io::Error),
    #[error(transparent)]
    Storage(#[from] ProviderError),
}
