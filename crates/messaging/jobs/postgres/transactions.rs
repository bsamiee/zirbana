use core::mem::DropGuard;
use std::sync::Arc;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::to_raw_value;
use sqlx::{Connection, PgConnection, types::Json};
use tokio::time::timeout;
use zirbana_postgres::errors::Cause;

use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, retry_transient, with_connection, with_request_timeout, with_timeout};
use crate::errors::{ErrorCode, JobsError, StepError};
use crate::job::{Lease, Outcome};
use crate::workflow::{Answer, Delivery, Question, Settlement};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Delivery<'_> {
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E>(&self, name: &str, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>) -> Result<R, StepError<E>> {
        let lease = &self.envelope.lease;
        self.run_step(name, false, async |ask, step, _| {
            let recording = self.transaction(async |postgres, connection| {
                let result = to_raw_value(&effect(connection).await.map_err(StepError::Handler)?).map_err(JobsError::from)?;
                self.worker.call((lease.id, lease.delivery), Question::Check { within: Some(ask.request) }).await?;
                let finishing = sqlx::query(postgres.schema().sql("SELECT jobs.finish_step($1, $2, $3, $4)")).bind(lease.id).bind(lease.delivery).bind(step).bind(Json(result));
                with_request_timeout(finishing.execute(connection)).await?;
                Ok(true)
            });
            let (_, committed) = Box::pin(recording).await?;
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
        self.worker.call((lease.id, lease.delivery), Question::Check { within: None }).await?;
        let (postgres, committed) = self
            .transaction(async |postgres, connection| {
                effect(connection).await.map_err(StepError::Handler)?;
                Ok(with_request_timeout(postgres.schema().complete(connection, lease)).await?)
            })
            .await?;
        if committed.is_err() {
            let completed = postgres.has_completed(lease).await.map(|stored| stored.then_some(()));
            confirmed(lease, committed, completed)?;
        }
        *self.settlement.lock() = Settlement::Transaction(Outcome::Completed);
        Ok(())
    }

    async fn transaction<E>(&self, apply: impl AsyncFnOnce(&Postgres, &mut PgConnection) -> Result<bool, StepError<E>>) -> Result<(&Postgres, Result<(), sqlx::Error>), StepError<E>> {
        let postgres = self.worker.postgres.as_ref().ok_or(JobsError::UnsupportedOperation { operation: "join a transaction" })?;
        let Lease { id, delivery, .. } = self.envelope.lease;
        let mut connection = DropGuard::new(with_request_timeout(postgres.pool().acquire()).await?, |connection| drop(connection.detach()));
        let mut transaction = with_request_timeout(connection.begin()).await?;
        let opening = sqlx::query(postgres.schema().sql("SELECT jobs.open_operation($1, $2)")).bind(id).bind(delivery);
        with_request_timeout(opening.execute(&mut *transaction)).await?;
        let applied = apply(postgres, &mut transaction).await.inspect_err(|failure| {
            if matches!(failure, StepError::Worker(error) if error.code() == Some(ErrorCode::NonDeterministic)) {
                *self.settlement.lock() = Settlement::Transaction(Outcome::Diverged);
            }
        });
        let ended = match applied {
            Ok(true) => with_timeout(REQUEST_LIMIT, transaction.commit()).await,
            Ok(false) | Err(_) => with_timeout(REQUEST_LIMIT, transaction.rollback()).await,
        };
        if ended.is_ok() {
            let _returned = timeout(RESPONSE_LIMIT, DropGuard::dismiss(connection).return_to_pool()).await;
        }
        match (applied?, ended) {
            (false, Err(rollback)) => Err(JobsError::from(rollback).into()),
            (_, committed) => Ok((postgres, committed)),
        }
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
