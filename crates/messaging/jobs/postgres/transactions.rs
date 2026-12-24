use core::convert::identity;
use core::sync::atomic::Ordering;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::to_raw_value;
use sqlx::error::DatabaseError;
use sqlx::{PgConnection, Transaction};
use tokio::time::timeout;

use super::schema::Schema;
use super::{REQUEST_LIMIT, is_unanswered, timed_out};
use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::Outcome;
use crate::workflow::Delivery;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Delivery<'_> {
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>) -> Result<R, StepError<E>> {
        self.once(name, async || {
            let (schema, mut transaction) = self.begin().await?;
            let result = effect(&mut transaction).await.map_err(StepError::Handler)?;
            let text = to_raw_value(&result).map_err(JobsError::from)?;
            schema.step(&mut *transaction, &self.envelope.lease, name, Some(&text)).await?;
            commit(transaction).await?;
            Ok((text, result))
        })
        .await
    }

    pub async fn complete_in_transaction<E>(&self, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<(), E>) -> Result<(), StepError<E>> {
        let _turn = self.turn.lock().await;
        let lease = &self.envelope.lease;
        let (schema, mut transaction) = self.begin().await?;
        effect(&mut transaction).await.map_err(StepError::Handler)?;
        match schema.complete(&mut *transaction, &lease.id, &lease.delivery).await {
            Ok(true) => Ok(commit(transaction).await?),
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

    async fn begin(&self) -> Result<(&Schema, Transaction<'static, sqlx::Postgres>), JobsError> {
        let postgres = self.worker.postgres.as_ref().ok_or(JobsError::UnsupportedOperation { operation: "join a transaction" })?;
        let mut transaction = postgres.pool().begin_with("BEGIN; SET LOCAL idle_in_transaction_session_timeout = 0; SET LOCAL transaction_timeout = 0").await?;
        postgres.schema().open_operation(&mut *transaction, &self.envelope.lease).await?;
        Ok((postgres.schema(), transaction))
    }
}

async fn commit(transaction: Transaction<'_, sqlx::Postgres>) -> Result<(), JobsError> {
    timeout(REQUEST_LIMIT, transaction.commit()).await.map_err(timed_out).and_then(identity).map_err(|source| {
        let is_unknown = match source.as_database_error().and_then(DatabaseError::code).as_deref().map(str::as_bytes) {
            Some(code) => matches!(code, b"40003" | [b'0', b'8', ..] | [b'5', b'7' | b'8', ..]),
            None => is_unanswered(&source),
        };
        if is_unknown { JobsError::CommitUnknown { source: source.into() } } else { source.into() }
    })
}
