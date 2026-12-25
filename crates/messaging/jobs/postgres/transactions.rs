use core::sync::atomic::Ordering;
use std::sync::Arc;

use backon::{ConstantBuilder, Retryable};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::to_raw_value;
use sqlx::{AssertSqlSafe, PgConnection, Transaction};
use tokio::time::timeout;

use super::{Postgres, REQUEST_LIMIT, ask, bounded, timed_out};
use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::{Lease, Outcome};
use crate::workflow::Delivery;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Delivery<'_> {
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>) -> Result<R, StepError<E>> {
        let lease = &self.envelope.lease;
        self.once(name, async || {
            let (postgres, mut transaction) = self.begin().await?;
            let result = effect(&mut transaction).await.map_err(StepError::Handler)?;
            let text = to_raw_value(&result).map_err(JobsError::from)?;
            bounded(postgres.schema().step(&mut *transaction, lease, name, Some(&text))).await?;
            let committed = commit(transaction).await;
            let recorded = self.worker.step(lease, name, None).await;
            confirmed(committed, recorded.map(|recorded| recorded.is_some()))?;
            Ok(result)
        })
        .await
    }

    pub async fn complete_in_transaction<E>(&self, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<(), E>) -> Result<(), StepError<E>> {
        let _turn = self.turn.lock().await;
        let lease = &self.envelope.lease;
        let (postgres, mut transaction) = self.begin().await?;
        effect(&mut transaction).await.map_err(StepError::Handler)?;
        match bounded(postgres.schema().complete(&mut *transaction, lease)).await {
            Ok(true) => {
                let committed = commit(transaction).await;
                let completed = match committed {
                    Ok(()) => Ok(true),
                    Err(_) => postgres.has_completed(lease).await,
                };
                Ok(confirmed(committed, completed)?)
            }
            Ok(false) => Ok(()),
            Err(error) if error.code() == Some(ErrorCode::NonDeterministic) => {
                bounded(transaction.rollback()).await?;
                self.released.store(true, Ordering::Relaxed);
                self.worker.complete(lease.completion(Outcome::Diverged)).await?;
                Err(JobsError::UnreadSteps { id: lease.id }.into())
            }
            Err(error) => Err(error.into()),
        }
    }

    async fn begin(&self) -> Result<(&Postgres, Transaction<'static, sqlx::Postgres>), JobsError> {
        let postgres = self.worker.postgres.as_ref().ok_or(JobsError::UnsupportedOperation { operation: "join a transaction" })?;
        let Lease { id, delivery, .. } = self.envelope.lease;
        let opening = postgres.schema().qualify(&format!(
            "BEGIN; SET LOCAL idle_in_transaction_session_timeout = 0; SET LOCAL transaction_timeout = 0; SELECT jobs.open_operation('{id}', '{delivery}')"
        ));
        Ok((postgres, bounded(postgres.pool().begin_with(AssertSqlSafe(opening))).await?))
    }
}

impl Postgres {
    async fn has_completed(&self, lease: &Lease) -> Result<bool, JobsError> {
        let asking = async || {
            let settled = sqlx::query_scalar(self.schema().sql("SELECT coalesce(settled = $2 AND outcome = 'done', false) FROM jobs.job WHERE id = $1 FOR SHARE"));
            ask(self.leases(), REQUEST_LIMIT, async |connection| settled.bind(lease.id).bind(lease.delivery).fetch_one(connection).await).await
        };
        asking.retry(ConstantBuilder::new().without_max_times()).when(JobsError::is_transient).await
    }
}

async fn commit(transaction: Transaction<'_, sqlx::Postgres>) -> Result<(), sqlx::Error> { timeout(REQUEST_LIMIT, transaction.commit()).await.map_err(timed_out).flatten() }

fn confirmed(committed: Result<(), sqlx::Error>, is_stored: Result<bool, JobsError>) -> Result<(), JobsError> {
    match (committed, is_stored) {
        (_, Ok(true)) => Ok(()),
        (Err(cause), Ok(false)) => Err(cause.into()),
        (Err(cause), Err(_)) => Err(JobsError::CommitUnknown { cause: Arc::new(cause) }),
        (Ok(()), Ok(false)) => Err(JobsError::UnexpectedReply),
        (Ok(()), Err(error)) => Err(error),
    }
}
