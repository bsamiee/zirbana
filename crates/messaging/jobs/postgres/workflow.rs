use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::value::{RawValue, to_raw_value};
use sqlx::types::Json;
use sqlx::{PgConnection, PgExecutor};

use super::queue::parse_lease;
use super::schema::Schema;
use super::{Postgres, TimeLimits};
use crate::errors::{JobsError, StepError};
use crate::job::Lease;
use crate::workflow::{HandlerRequest, HandlerResponse, SignalResult, idempotency_key};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Postgres {
    pub async fn signal(&self, queue: &str, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        let payload = to_raw_value(payload)?;
        let woken = TimeLimits::default().run(self.pool(), async |connection| self.schema().signal_raw(connection, queue, name, &payload).await).await?;
        self.0.subscriptions.notify(queue);
        Ok(woken)
    }

    pub async fn route_to_version(&self, queue: &str, version: &str) -> Result<(), JobsError> {
        let route = sqlx::query(self.schema().sql("SELECT jobs.route_to_version($1, $2)")).bind(queue).bind(version);
        TimeLimits::default().run(self.pool(), async |connection| route.execute(connection).await).await?;
        self.0.subscriptions.notify(queue);
        Ok(())
    }
}

impl Schema {
    pub async fn signal<'executor>(&self, executor: impl PgExecutor<'executor>, queue: &str, name: &str, payload: &impl Serialize) -> Result<usize, JobsError> {
        self.signal_raw(executor, queue, name, &to_raw_value(payload)?).await
    }

    pub async fn handle<'executor>(&self, executor: impl PgExecutor<'executor>, request: &HandlerRequest) -> Result<HandlerResponse, JobsError> {
        match request {
            HandlerRequest::Step { id, delivery, name, result } => Ok(HandlerResponse::Step { result: self.step_raw(executor, (id, delivery), name, result.as_deref()).await? }),
            HandlerRequest::Sleep { id, delivery, duration } => {
                let (id, delivery) = parse_lease(id, delivery)?;
                let sleep = sqlx::query_scalar::<_, bool>(self.sql("SELECT jobs.sleep($1, $2, $3)")).bind(id).bind(delivery).bind(duration.get());
                Ok(HandlerResponse::Sleep(sleep.fetch_one(executor).await?))
            }
            HandlerRequest::Wait { id, delivery, name, timeout } => {
                let (id, delivery) = parse_lease(id, delivery)?;
                let wait = sqlx::query_scalar::<_, Option<Json<SignalResult>>>(self.sql("SELECT jobs.wait($1, $2, $3, $4)")).bind(id).bind(delivery).bind(name).bind(timeout.get());
                Ok(HandlerResponse::Wait(wait.fetch_one(executor).await?.map(|Json(result)| result)))
            }
            HandlerRequest::Signal { queue, name, payload } => self.signal_raw(executor, queue, name, payload).await.map(HandlerResponse::Signal),
            HandlerRequest::Key { id, name } => Ok(HandlerResponse::Key(idempotency_key(id, name).to_string())),
        }
    }

    pub(crate) async fn step<R: Serialize + DeserializeOwned, E>(
        &self,
        connection: &mut PgConnection,
        lease: &Lease,
        name: &str,
        effect: impl AsyncFnOnce(&mut PgConnection) -> Result<R, E>,
    ) -> Result<R, StepError<E>> {
        let identity = (lease.id.as_str(), lease.delivery.as_str());
        match self.step_raw(&mut *connection, identity, name, None).await? {
            Some(recorded) => Ok(serde_path_to_error::deserialize(recorded.as_ref()).map_err(JobsError::from)?),
            None => {
                let result = effect(connection).await.map_err(StepError::Handler)?;
                let recorded = to_raw_value(&result).map_err(JobsError::from)?;
                self.step_raw(connection, identity, name, Some(&recorded)).await?;
                Ok(result)
            }
        }
    }

    pub(crate) async fn begin_completion(&self, connection: &mut PgConnection, lease: &Lease) -> Result<bool, JobsError> {
        let (id, delivery) = parse_lease(&lease.id, &lease.delivery)?;
        Ok(sqlx::query_scalar(self.sql("SELECT jobs.begin_completion($1, $2)")).bind(id).bind(delivery).fetch_one(connection).await?)
    }

    async fn step_raw<'executor>(&self, executor: impl PgExecutor<'executor>, (id, delivery): (&str, &str), name: &str, result: Option<&RawValue>) -> Result<Option<Box<RawValue>>, JobsError> {
        let (id, delivery) = parse_lease(id, delivery)?;
        let step = sqlx::query_scalar::<_, Option<Json<Box<RawValue>>>>(self.sql("SELECT jobs.step($1, $2, $3, $4)")).bind(id).bind(delivery).bind(name).bind(result.map(Json));
        Ok(step.fetch_one(executor).await?.map(|Json(value)| value))
    }

    async fn signal_raw<'executor>(&self, executor: impl PgExecutor<'executor>, queue: &str, name: &str, payload: &RawValue) -> Result<usize, JobsError> {
        let woken = sqlx::query_scalar::<_, i32>(self.sql("SELECT jobs.signal($1, $2, $3::json)")).bind(queue).bind(name).bind(payload.get()).fetch_one(executor).await?;
        Ok(usize::try_from(woken).map_err(|source| sqlx::Error::Decode(Box::new(source)))?)
    }
}
