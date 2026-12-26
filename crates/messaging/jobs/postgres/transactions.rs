use core::sync::atomic::Ordering;
use std::sync::Arc;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::to_raw_value;
use sqlx::{AssertSqlSafe, PgConnection, Transaction};
use zirbana_postgres::errors::Cause;

use super::{Postgres, REQUEST_LIMIT, retry_transient, with_connection, with_request_timeout, with_timeout};
use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::{Lease, Outcome};
use crate::workflow::{Answer, Call, Delivery, OperationKind, StepRequest};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Delivery<'_> {
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>) -> Result<R, StepError<E>> {
        let lease = &self.envelope.lease;
        self.run_step(name, async |request, step| {
            let (postgres, mut transaction) = self.begin().await?;
            let result = effect(&mut transaction).await.map_err(StepError::Handler)?;
            self.worker.call((lease.id, lease.delivery), Call::Check { within: Some(request) }).await?;
            let step = StepRequest { result: Some(to_raw_value(&result).map_err(JobsError::from)?), ..step };
            with_request_timeout(postgres.schema().record_step(&mut *transaction, &step)).await?;
            let committed = with_timeout(REQUEST_LIMIT, transaction.commit()).await;
            let recorded = self.worker.ask(lease, request, (OperationKind::Step, name), None, None).await;
            confirmed(committed, recorded.map(|recorded| matches!(recorded, Answer::Recorded(_))))?;
            Ok(result)
        })
        .await
    }

    pub async fn complete_in_transaction<E>(&self, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<(), E>) -> Result<(), StepError<E>> {
        let lease = &self.envelope.lease;
        self.worker.call((lease.id, lease.delivery), Call::Check { within: None }).await?;
        let (postgres, mut transaction) = self.begin().await?;
        effect(&mut transaction).await.map_err(StepError::Handler)?;
        match with_request_timeout(postgres.schema().complete(&mut *transaction, lease)).await {
            Ok(true) => {
                let committed = with_timeout(REQUEST_LIMIT, transaction.commit()).await;
                let completed = match committed {
                    Ok(()) => Ok(true),
                    Err(_) => postgres.has_completed(lease).await,
                };
                Ok(confirmed(committed, completed)?)
            }
            Ok(false) => Ok(()),
            Err(error) if error.code() == Some(ErrorCode::NonDeterministic) => {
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
        let opening =
            postgres.schema().qualify(&format!("BEGIN; SET LOCAL idle_in_transaction_session_timeout = 0; SET LOCAL transaction_timeout = 0; SELECT jobs.open_operation('{id}', '{delivery}')"));
        Ok((postgres, with_request_timeout(postgres.pool().begin_with(AssertSqlSafe(opening))).await?))
    }
}

impl Postgres {
    async fn has_completed(&self, lease: &Lease) -> Result<bool, JobsError> {
        let settled = "SELECT coalesce(settled = $2 AND outcome = 'done', false) FROM jobs.job WHERE id = $1 FOR SHARE";
        let asking = async || {
            let settled = sqlx::query_scalar(self.schema().sql(settled)).bind(lease.id).bind(lease.delivery);
            with_connection(self.leases(), REQUEST_LIMIT, async |connection| settled.fetch_one(connection).await).await
        };
        retry_transient(asking).await
    }
}

fn confirmed(committed: Result<(), sqlx::Error>, is_stored: Result<bool, JobsError>) -> Result<(), JobsError> {
    match (committed, is_stored) {
        (Ok(()), is_stored) => is_stored.map(drop),
        (Err(_), Ok(true)) => Ok(()),
        (Err(cause), Err(_)) if Cause::from(&cause) == Cause::Unreachable => Err(JobsError::CommitUnknown { cause: Arc::new(cause) }),
        (Err(cause), _) => Err(cause.into()),
    }
}
