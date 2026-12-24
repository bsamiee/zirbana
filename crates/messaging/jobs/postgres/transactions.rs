use core::convert::identity;
use core::sync::atomic::Ordering;
use core::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::to_raw_value;
use sqlx::error::DatabaseError;
use sqlx::{PgConnection, Transaction};
use tokio::time::timeout;

use super::{REQUEST_LIMIT, is_unanswered, timed_out};
use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::Outcome;
use crate::workflow::Delivery;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<T> Delivery<'_, T> {
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>) -> Result<R, StepError<E>> {
        let _turn = self.turn.lock().await;
        let lease = &self.envelope.lease;
        match self.worker.step(lease, name, None).await? {
            Some(recorded) => Ok(serde_path_to_error::deserialize(recorded.as_ref()).map_err(JobsError::from)?),
            None => {
                let (schema, mut transaction) = self.begin().await?;
                let result = effect(&mut transaction).await.map_err(StepError::Handler)?;
                schema.step(&mut *transaction, lease, name, Some(&to_raw_value(&result).map_err(JobsError::from)?)).await?;
                commit(transaction, REQUEST_LIMIT).await?;
                Ok(result)
            }
        }
    }

    pub async fn complete_in_transaction<E>(&self, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<(), E>) -> Result<(), StepError<E>> {
        let _turn = self.turn.lock().await;
        let lease = &self.envelope.lease;
        let (schema, mut transaction) = self.begin().await?;
        effect(&mut transaction).await.map_err(StepError::Handler)?;
        match schema.complete(&mut *transaction, &lease.id, &lease.delivery).await {
            Ok(true) => Ok(commit(transaction, REQUEST_LIMIT).await?),
            Ok(false) => Ok(transaction.rollback().await.map_err(JobsError::from)?),
            Err(error) if error.code() == Some(ErrorCode::NonDeterministic) => {
                transaction.rollback().await.map_err(JobsError::from)?;
                self.released.store(true, Ordering::Relaxed);
                self.worker.complete(lease.completion(Outcome::Diverged)).await?;
                Err(error.into())
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn begin(&self) -> Result<(&super::schema::Schema, Transaction<'static, sqlx::Postgres>), JobsError> {
        let (postgres, lease) = (self.worker.postgres.as_ref().ok_or(JobsError::UnsupportedOperation { operation: "join a transaction" })?, &self.envelope.lease);
        let mut transaction = postgres.pool().begin_with("BEGIN; SET LOCAL idle_in_transaction_session_timeout = 0; SET LOCAL transaction_timeout = 0").await?;
        postgres.schema().open_operation(&mut *transaction, lease).await?;
        Ok((postgres.schema(), transaction))
    }
}

pub(super) async fn commit(transaction: Transaction<'_, sqlx::Postgres>, limit: Duration) -> Result<(), JobsError> {
    timeout(limit, transaction.commit()).await.map_err(timed_out).and_then(identity).map_err(|source| {
        let is_unknown = match source.as_database_error().and_then(DatabaseError::code).as_deref().map(str::as_bytes) {
            Some(code) => matches!(code, b"40003" | [b'0', b'8', ..] | [b'5', b'7' | b'8', ..]),
            None => is_unanswered(&source),
        };
        if is_unknown { JobsError::CommitUnknown { source: source.into() } } else { source.into() }
    })
}
