use std::sync::Arc;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::to_raw_value;
use sqlx::{AssertSqlSafe, PgConnection, Transaction, types::Json};
use zirbana_postgres::errors::Cause;

use super::{Postgres, REQUEST_LIMIT, retry_transient, with_connection, with_request_timeout, with_timeout};
use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::{Lease, Outcome};
use crate::workflow::{Answer, Call, Delivery, Settlement};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Delivery<'_> {
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>) -> Result<R, StepError<E>> {
        let lease = &self.envelope.lease;
        self.run_step(name, false, async |ask, step, _| {
            let (postgres, mut transaction) = self.begin().await?;
            let result_text = to_raw_value(&effect(&mut transaction).await.map_err(StepError::Handler)?).map_err(JobsError::from)?;
            self.worker.call((lease.id, lease.delivery), Call::Check { within: Some(ask.request) }).await?;
            let finishing = sqlx::query(postgres.schema().sql("SELECT jobs.finish_step($1, $2, $3, $4)")).bind(lease.id).bind(lease.delivery).bind(step).bind(Json(result_text.as_ref()));
            with_request_timeout(finishing.execute(&mut *transaction)).await.inspect_err(|error| self.record_divergence(error))?;
            let committed = with_timeout(REQUEST_LIMIT, transaction.commit()).await;
            let recorded = self.ask(ask).await.map(Answer::recorded);
            confirmed(lease, committed, recorded).map(Answer::Recorded).map_err(StepError::from)
        })
        .await
    }

    pub async fn complete_in_transaction<E>(&self, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<(), E>) -> Result<(), StepError<E>> {
        let lease = &self.envelope.lease;
        match &mut *self.settlement.lock() {
            state @ Settlement::Open => *state = Settlement::Transaction(Outcome::Retry { delay: None, reason: None }),
            _ => return Err(JobsError::UnsupportedOperation { operation: "complete the same delivery twice" }.into()),
        }
        self.worker.call((lease.id, lease.delivery), Call::Check { within: None }).await?;
        let (postgres, mut transaction) = self.begin().await?;
        effect(&mut transaction).await.map_err(StepError::Handler)?;
        let applied = with_request_timeout(postgres.schema().complete(&mut *transaction, lease)).await.inspect_err(|error| self.record_divergence(error))?;
        if applied {
            let committed = with_timeout(REQUEST_LIMIT, transaction.commit()).await;
            if committed.is_err() {
                let completed = postgres.has_completed(lease).await.map(|stored| stored.then_some(()));
                confirmed(lease, committed, completed)?;
            }
        } else {
            with_request_timeout(transaction.rollback()).await?;
        }
        *self.settlement.lock() = Settlement::Transaction(Outcome::Completed);
        Ok(())
    }

    fn record_divergence(&self, error: &JobsError) {
        if error.code() == Some(ErrorCode::NonDeterministic) {
            *self.settlement.lock() = Settlement::Transaction(Outcome::Diverged);
        }
    }

    async fn begin(&self) -> Result<(&Postgres, Transaction<'static, sqlx::Postgres>), JobsError> {
        let postgres = self.worker.postgres.as_ref().ok_or(JobsError::UnsupportedOperation { operation: "join a transaction" })?;
        let Lease { id, delivery, .. } = self.envelope.lease;
        let opening = postgres.schema().qualify(&format!("BEGIN; SELECT jobs.open_operation('{id}', '{delivery}')"));
        Ok((postgres, with_request_timeout(postgres.pool().begin_with(AssertSqlSafe(opening))).await?))
    }
}

impl Postgres {
    pub(crate) async fn has_completed(&self, lease: &Lease) -> Result<bool, JobsError> {
        let settled = "SELECT coalesce(settled = $2 AND outcome = 'done', false) FROM jobs.job WHERE id = $1 FOR SHARE";
        let asking = async || {
            let settled = sqlx::query_scalar(self.schema().sql(settled)).bind(lease.id).bind(lease.delivery);
            with_connection(self.leases(), REQUEST_LIMIT, async |connection| settled.fetch_one(connection).await).await
        };
        retry_transient(asking).await
    }
}

fn confirmed<T>(lease: &Lease, committed: Result<(), sqlx::Error>, is_stored: Result<Option<T>, JobsError>) -> Result<T, JobsError> {
    match (committed, is_stored) {
        (_, Ok(Some(value))) => Ok(value),
        (Ok(()), missing) => missing?.ok_or_else(|| lease.lost()),
        (Err(cause), Err(_)) if cause.as_database_error().is_none() || Cause::from(&cause) == Cause::Unreachable => Err(JobsError::CommitUnknown { cause: Arc::new(cause) }),
        (Err(cause), _) => Err(cause.into()),
    }
}
