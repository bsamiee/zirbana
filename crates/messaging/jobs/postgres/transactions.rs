use core::mem::DropGuard;
use std::{io::ErrorKind, sync::Arc};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::to_raw_value;
use sqlx::{Connection, PgConnection, types::Json};
use tokio::time::timeout;
use zirbana_postgres::errors::kind;

use super::{Postgres, REQUEST_LIMIT, RESPONSE_LIMIT, consumer::Consumer, with_request_timeout, with_timeout};
use crate::errors::JobsError;
use crate::job::{CancellationReason, Lease};
use crate::operation::{Action, Answer, Operation, Reservation};
use crate::worker::delivery::{Delivery, LeaseGuard, StepError, Steps};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Steps {
    pub async fn step_in_transaction<R: Serialize + DeserializeOwned, E: From<JobsError>>(
        &mut self,
        name: &str,
        effect: impl AsyncFnOnce(&mut Self, &mut PgConnection) -> Result<R, E>,
    ) -> Result<R, E> {
        let recorded = self.perform(Operation::Step { name: name.to_owned() }, async |call, Reservation { key, .. }| {
            let lease = &call.guard().envelope.lease;
            let committed = call.guard().transaction(async |postgres, connection| {
                let result = to_raw_value(&effect(&mut call.steps(), connection).await.map_err(StepError::Handler)?).map_err(JobsError::from)?;
                call.ask(Action::Prepare).await?;
                let finishing = sqlx::query(postgres.schema().sql("SELECT jobs.finish_step($1, $2, $3, $4)")).bind(lease.id).bind(lease.delivery).bind(key).bind(Json(result));
                with_request_timeout(finishing.execute(connection)).await?;
                Ok(true)
            });
            let committed = Box::pin(committed).await?;
            Ok(confirmed(lease, committed, call.ask(Action::Read).await)?)
        });
        recorded.await
    }
}

impl Delivery<'_> {
    pub async fn complete_in_transaction<E: From<JobsError>>(mut self, effect: impl AsyncFnOnce(&mut PgConnection) -> Result<(), E>) -> Result<(), E> {
        let call = self.call();
        let (guard, lease) = (call.guard(), &call.guard().envelope.lease);
        let completing = async {
            call.ask(Action::Open { within: None, branch: String::new(), operation: Operation::Completion }).await?;
            let completion = guard.transaction(async |postgres, connection| {
                effect(connection).await.map_err(StepError::Handler)?;
                Ok(with_request_timeout(postgres.schema().complete(connection, lease)).await?)
            });
            match completion.await? {
                Ok(()) => Ok(()),
                Err(cause) => Ok(confirmed(lease, Err(cause), call.ask(Action::Read).await).map(drop)?),
            }
        };
        let completed = completing.await;
        call.end(completed)
    }
}

impl LeaseGuard {
    async fn transaction<E>(&self, apply: impl AsyncFnOnce(&Postgres, &mut PgConnection) -> Result<bool, StepError<E>>) -> Result<Result<(), sqlx::Error>, StepError<E>> {
        let Consumer { postgres, .. } = self.link.store.downcast_ref::<Consumer>().ok_or(JobsError::UnsupportedOperation { operation: "join a transaction" })?;
        let Lease { id, delivery, .. } = self.envelope.lease;
        let mut connection = DropGuard::new(with_request_timeout(postgres.pool().acquire()).await?, |connection| drop(connection.detach()));
        let mut transaction = with_request_timeout(connection.begin()).await?;
        let opening = sqlx::query(postgres.schema().sql("SELECT jobs.open_operation($1, $2)")).bind(id).bind(delivery);
        with_request_timeout(opening.execute(&mut *transaction)).await?;
        let applied = apply(postgres, &mut transaction).await;
        let ended = match applied {
            Ok(true) => with_timeout(REQUEST_LIMIT, transaction.commit()).await,
            Ok(false) | Err(_) => with_timeout(REQUEST_LIMIT, transaction.rollback()).await,
        };
        if ended.is_ok() {
            let _returned = timeout(RESPONSE_LIMIT, DropGuard::dismiss(connection).return_to_pool()).await;
        }
        match (applied?, ended) {
            (false, Err(rollback)) => Err(JobsError::from(rollback).into()),
            (_, committed) => Ok(committed),
        }
    }
}

fn confirmed(lease: &Lease, committed: Result<(), sqlx::Error>, stored: Result<Answer, JobsError>) -> Result<Answer, JobsError> {
    match (committed, stored) {
        (_, Ok(answer @ Answer::Recorded(_))) => Ok(answer),
        (Ok(()), stored) => stored.and_then(|_unrecorded| Err(lease.revoked(CancellationReason::Lost))),
        (Err(cause), Err(_)) if cause.as_database_error().is_none() || matches!(kind(&cause), ErrorKind::HostUnreachable | ErrorKind::StorageFull) =>
            Err(JobsError::CommitUnknown { cause: Arc::new(cause) }),
        (Err(cause), _) => Err(cause.into()),
    }
}
