use std::{io::ErrorKind, sync::Arc};

use sqlx::error::DatabaseError;
use zirbana_postgres::errors::kind;

use crate::errors::{ErrorCode, JobsError};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl From<&sqlx::Error> for ErrorCode {
    fn from(source: &sqlx::Error) -> Self {
        let state = source.as_database_error().and_then(DatabaseError::code);
        state.as_deref().and_then(Self::from_state).unwrap_or_else(|| match kind(source) {
            ErrorKind::HostUnreachable | ErrorKind::ResourceBusy | ErrorKind::StorageFull => Self::Unavailable,
            _ => Self::Refused,
        })
    }
}

impl From<sqlx::Error> for JobsError {
    fn from(cause: sqlx::Error) -> Self { Self::Store { code: ErrorCode::from(&cause), kind: kind(&cause), cause: Arc::new(cause) } }
}
