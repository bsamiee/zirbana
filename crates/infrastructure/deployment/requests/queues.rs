use core::{fmt, num::NonZero, str::FromStr};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;
use sqlx::PgConnection;
use uuid::Uuid;
use zirbana::reference::{Address, LOCAL};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{ConflictResolution, Statistics};
use zirbana_jobs::{DeadLetterCause, DeadLetterFilter, InitialPosition, JobStatus, JobsError};

use super::{Moment, declared};
use crate::DeploymentError;
use crate::continuity::Database;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::Target;
use crate::services::postgres::queues::operator::{Direction, Queues, Selection};

// --- [VALUES] --------------------------------------------------------------------------

const PAGE: NonZero<u16> = const { NonZero::new(100).unwrap() };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueTarget {
    #[arg(help = "Queue or stream address, such as queue:orders or app:shop/stream:events")]
    pub address: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[command(flatten)]
    pub database: Option<Database>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueStatus {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Read the state of one job or stream delivery by UUID")]
    pub job: Option<Uuid>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueDead {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Find dead letters by the job key or stream ordering key")]
    pub key: Option<String>,
    #[arg(long, help = "Read dead letters for this consumer group")]
    pub group: Option<String>,
    #[arg(long, help = "Filter by cause (cancelled, failed, attempts or diverged)")]
    pub cause: Option<DeadLetterCause>,
    #[arg(long, value_name = "TIME/UUID", help = "Continue after this finished time and job UUID")]
    pub after: Option<After>,
    #[arg(long, help = "Maximum dead letters to return")]
    pub limit: Option<NonZero<u16>>,
}

#[derive(Debug, Clone, Copy, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "RFC 3339 timestamp, a slash, then the UUID of the last result")]
pub struct After(Timestamp, Uuid);

impl FromStr for After {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        text.rsplit_once('/').and_then(|(at, id)| Some(Self(at.parse().ok()?, id.parse().ok()?))).ok_or("use a timestamp and UUID separated by a slash")
    }
}

macro_rules! dead_requests {
    ($($name:ident => $handler:ident, $method:ident;)+) => {$(
        #[derive(Debug, Deserialize, JsonSchema, clap::Args)]
        pub struct $name {
            #[command(flatten)]
            #[serde(flatten)]
            pub target: QueueTarget,
            #[arg(long, help = "The job UUID from queue dead")]
            pub job: Uuid,
            #[arg(long, help = "The finished timestamp of that failure from queue dead")]
            pub finished: Moment,
        }

        pub(super) async fn $handler(request: $name, run: &Run, host: &Host) -> Result<(<$name as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
            let $name { target, job, finished: Moment(finished) } = request;
            target.run(run, host, Selection::One(Direction::Receiving), async |connection, schema, queue| schema.$method(connection, queue, job, finished).await).await
        }
    )+};
}

dead_requests! {
    QueueReplay => replay, replay;
    QueueRelease => release, release_dead;
    QueueDiscard => discard, discard_dead;
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueCancel {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "UUID of the unfinished job to cancel")]
    pub job: Uuid,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueuePause {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Resume leasing new deliveries")]
    #[serde(default)]
    pub resume: bool,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueSeek {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Consumer group whose position will move")]
    pub group: String,
    #[arg(long, help = "Read from start, end or a record position")]
    pub position: Position,
}

#[derive(Debug, Clone, Copy, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "Start, end or an unsigned stream position")]
pub struct Position(InitialPosition);

impl FromStr for Position {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "start" => Ok(InitialPosition::Start),
            "end" => Ok(InitialPosition::End),
            _ => text.parse::<i64>().ok().and_then(|position| u64::try_from(position).ok()).map(InitialPosition::At).ok_or("use start, end or an unsigned stream position"),
        }
        .map(Self)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueConflicts {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, value_name = "TIME/UUID", help = "Continue after this conflict time and message UUID in the sending database")]
    pub after: Option<After>,
    #[arg(long, help = "Maximum conflicting messages to return per sending database")]
    pub limit: Option<NonZero<u16>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueResolve {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "UUID of the message from queue conflicts")]
    pub message: Uuid,
    #[arg(long, help = "Requeue the message with a new UUID or discard it")]
    pub resolution: ConflictResolution,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct QueueVersion {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long = "worker-version", help = "Worker version that will take started jobs")]
    pub version: String,
    #[arg(long, help = "For a stream, select the consumer group to route")]
    pub group: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[schemars(rename = "QueueReport_of_{T}")]
pub struct QueueReport<T> {
    pub address: Address,
    pub databases: Vec<DatabaseReport<T>>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[schemars(rename = "DatabaseReport_of_{T}")]
pub struct DatabaseReport<T> {
    pub database: Database,
    pub result: T,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum QueueState {
    Statistics(Statistics),
    Job(Option<JobStatus>),
}

impl<T: Serialize> fmt::Display for QueueReport<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.databases.as_slice() {
            [] => writeln!(f, "No sending database holds {}", self.address),
            databases => databases.iter().try_for_each(|DatabaseReport { database, result }| {
                writeln!(f, "{} in {database}", self.address)?;
                writeln!(f, "{}", serde_json::to_string_pretty(result).map_err(|_| fmt::Error)?)
            }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl QueueTarget {
    async fn run<T>(
        self,
        lifetime: &Run,
        host: &Host,
        selection: Selection,
        work: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(QueueReport<T>, Vec<DeploymentError>), DeploymentError> {
        let Self { address, environment, database } = self;
        declared(lifetime, host, environment.name(), async |run, document| {
            let named = environment.environment(document)?;
            let operator = Operator::connecting(run, document, named, host);
            let state = run.bounded(async || operator.state().await).await?;
            let queues = Queues { operator: &operator, state: &state };
            let (results, failures) = queues.apply(run, &address, database.as_ref(), selection, work).await?;
            let failures = match results.as_slice() {
                [] => {
                    DeploymentError::all(failures)?;
                    match selection {
                        Selection::All(Direction::Both) => return Err(DeploymentError::Resource { address: Box::new(address), reason: "no recorded database holds this queue or stream".to_owned() }),
                        _ => Vec::new(),
                    }
                }
                _ => failures,
            };
            let databases = results.into_iter().map(|(name, result)| DatabaseReport { database: name, result }).collect();
            Ok((QueueReport { address, databases }, failures))
        })
        .await
    }
}

pub(super) async fn status(QueueStatus { target, job }: QueueStatus, run: &Run, host: &Host) -> Result<(<QueueStatus as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    let selection = job.map_or(Selection::All(Direction::Both), |_| Selection::One(Direction::Receiving));
    target
        .run(run, host, selection, async |connection, schema, queue| match job {
            Some(id) => schema.status(connection, queue, id).await.map(QueueState::Job),
            None => schema.statistics_for(connection, queue).await.map(QueueState::Statistics),
        })
        .await
}

pub(super) async fn dead(
    QueueDead { target, key, group, cause, after, limit }: QueueDead,
    run: &Run,
    host: &Host,
) -> Result<(<QueueDead as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    let filter = DeadLetterFilter { limit: limit.unwrap_or(PAGE), cause, after: after.map(|After(at, id)| (at, id)), key, group };
    target.run(run, host, Selection::One(Direction::Receiving), async |connection, schema, queue| schema.dead_letters(connection, queue, filter.clone()).await).await
}

pub(super) async fn cancel(QueueCancel { target, job }: QueueCancel, run: &Run, host: &Host) -> Result<(<QueueCancel as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    target.run(run, host, Selection::One(Direction::Receiving), async |connection, schema, queue| schema.cancel(connection, queue, job).await).await
}

pub(super) async fn pause(QueuePause { target, resume }: QueuePause, run: &Run, host: &Host) -> Result<(<QueuePause as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    target.run(run, host, Selection::One(Direction::Receiving), async |connection, schema, queue| schema.pause(connection, queue, !resume).await).await
}

pub(super) async fn seek(QueueSeek { target, group, position }: QueueSeek, run: &Run, host: &Host) -> Result<(<QueueSeek as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    target.run(run, host, Selection::One(Direction::Receiving), async |connection, schema, queue| schema.seek(connection, queue, &group, position.0).await).await
}

pub(super) async fn conflicts(
    QueueConflicts { target, limit, after }: QueueConflicts,
    run: &Run,
    host: &Host,
) -> Result<(<QueueConflicts as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    let after = after.map(|After(at, id)| (at, id));
    target.run(run, host, Selection::All(Direction::Forwarding), async |connection, schema, queue| schema.conflicts(connection, queue, limit.unwrap_or(PAGE), after).await).await
}

pub(super) async fn resolve(
    QueueResolve { target, message, resolution }: QueueResolve,
    run: &Run,
    host: &Host,
) -> Result<(<QueueResolve as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    target.run(run, host, Selection::One(Direction::Forwarding), async |connection, schema, queue| schema.resolve_conflict(connection, queue, message, resolution).await).await
}

pub(super) async fn version(
    QueueVersion { target, version, group }: QueueVersion,
    run: &Run,
    host: &Host,
) -> Result<(<QueueVersion as super::Operation>::Output, Vec<DeploymentError>), DeploymentError> {
    target.run(run, host, Selection::One(Direction::Receiving), async |connection, schema, queue| schema.route_to_version(connection, queue, &version, group.as_deref()).await).await
}
