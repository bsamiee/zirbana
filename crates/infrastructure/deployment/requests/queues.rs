use core::{fmt, num::NonZero, str::FromStr};
use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;
use sqlx::PgConnection;
use uuid::Uuid;
use zirbana::reference::{Address, LOCAL};
use zirbana_jobs::postgres::schema::{Residence, Schema};
use zirbana_jobs::postgres::{ConflictResolution, ConflictingMessage, OpenWork, Statistics};
use zirbana_jobs::{DeadLetter, DeadLetterCause, DeadLetterFilter, GroupChange, InitialPosition, JobStatus, JobsError, Occurrence, Replay};

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::definition::target::Target;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::services::postgres::queues::operator::{Queues, Selection};
use crate::state::work::continuity::Database;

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

impl QueueTarget {
    async fn run<T>(
        self,
        lifetime: &Run,
        host: &Host,
        selection: Selection,
        work: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(QueueReport<T>, Vec<DeploymentError>), DeploymentError> {
        self.operate(lifetime, host, async |run, queues, address, database| queues.apply(run, address, database, selection, work).await).await
    }

    async fn operate<T>(
        self,
        lifetime: &Run,
        host: &Host,
        work: impl AsyncFnOnce(&Run, &Queues<'_, '_>, &Address, Option<&Database>) -> Result<(Vec<(Database, T)>, Vec<DeploymentError>), DeploymentError>,
    ) -> Result<(QueueReport<T>, Vec<DeploymentError>), DeploymentError> {
        let Self { address, environment, database } = self;
        declared(lifetime, host, environment.name(), async |run, document| {
            let named = environment.environment(document)?;
            let operator = Operator::connecting(run, document, named, host);
            let state = run.bounded(async || operator.state().await).await?;
            let queues = Queues { operator: &operator, state: &state };
            let (results, failures) = work(run, &queues, &address, database.as_ref()).await?;
            let databases = results.into_iter().map(|(source, result)| DatabaseReport { database: source, result }).collect();
            Ok((QueueReport { address, databases }, failures))
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueueStatus {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Read the state of one job or stream delivery by UUID")]
    pub job: Option<Uuid>,
}

impl Operation for QueueStatus {
    type Answer<'answer> = Single<QueueReport<QueueState>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, job } = self;
        let (report, failures) = match job {
            Some(id) => target.run(run, host, Selection::Receiver, async |connection, schema, queue| schema.queue(queue).status(connection, id).await.map(QueueState::Job)).await,
            None => activity(target, run, host).await,
        }?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueueDead {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Find dead letters by the job key or stream ordering key")]
    pub key: Option<String>,
    #[arg(long, help = "Read dead letters for this consumer group")]
    pub group: Option<String>,
    #[arg(long, help = "Filter by cause (cancelled, failed, attempts, expired, diverged or invalid)")]
    pub cause: Option<DeadLetterCause>,
    #[arg(long, value_name = "TIME/UUID", help = "Continue after this dead letter of the former page")]
    pub after: Option<Occurrence>,
    #[arg(long, help = "Maximum dead letters to return")]
    pub limit: Option<NonZero<u16>>,
}

impl Operation for QueueDead {
    type Answer<'answer> = Single<QueueReport<BTreeMap<Occurrence, DeadLetter>>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, key, group, cause, after, limit } = self;
        let filter = DeadLetterFilter { limit: limit.unwrap_or(PAGE), cause, after, key, group };
        let page = async |connection: &mut PgConnection, schema: &Schema, queue: &str| {
            let letters = schema.queue(queue).dead_letters(connection, filter.clone()).await?;
            Ok::<_, JobsError>(letters.into_iter().map(|letter| (letter.occurrence(), letter)).collect::<BTreeMap<_, _>>())
        };
        let (report, failures) = target.run(run, host, Selection::Receiver, page).await?;
        reply.send_partial(report, |_| failures)
    }
}

macro_rules! dead_requests {
    ($($name:ident => $method:ident, $result:ty;)+) => {$(
        #[derive(Debug, Deserialize, JsonSchema, clap::Args)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            #[command(flatten)]
            #[serde(flatten)]
            pub target: QueueTarget,
            #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
            pub letter: Occurrence,
        }

        impl Operation for $name {
            type Answer<'answer> = Single<QueueReport<$result>>;

            async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
                let Self { target, letter } = self;
                let (report, failures) = target.run(run, host, Selection::Receiver, async |connection, schema, queue| schema.queue(queue).$method(connection, letter).await).await?;
                reply.send_partial(report, |_| failures)
            }
        }
    )+};
}

dead_requests! {
    QueueReplay => replay, Replay;
    QueueRelease => release_dead, bool;
    QueueDiscard => discard_dead, bool;
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueueCancel {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "UUID of the unfinished job to cancel")]
    pub job: Uuid,
}

impl Operation for QueueCancel {
    type Answer<'answer> = Single<QueueReport<bool>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, job } = self;
        let (report, failures) = target.run(run, host, Selection::Receiver, async |connection, schema, queue| schema.queue(queue).cancel(connection, job).await).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueuePause {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Resume leasing new deliveries")]
    #[serde(default)]
    pub resume: bool,
}

impl Operation for QueuePause {
    type Answer<'answer> = Single<QueueReport<bool>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, resume } = self;
        let (report, failures) = target.run(run, host, Selection::Receiver, async |connection, schema, queue| schema.queue(queue).pause(connection, !resume).await).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueueSeek {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "Consumer group whose position will move")]
    pub group: String,
    #[arg(long, help = "Read from start, end or a record position")]
    pub position: Position,
}

impl Operation for QueueSeek {
    type Answer<'answer> = Single<QueueReport<GroupChange>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, group, position } = self;
        let (report, failures) = target.run(run, host, Selection::Receiver, async |connection, schema, queue| schema.stream(queue).group(&group).seek(connection, position.0).await).await?;
        reply.send_partial(report, |_| failures)
    }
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
#[serde(deny_unknown_fields)]
pub struct QueueConflicts {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, value_name = "TIME/UUID", help = "Continue after this message of the former page, in one sending database")]
    pub after: Option<Occurrence>,
    #[arg(long, help = "Maximum conflicting messages to return per sending database")]
    pub limit: Option<NonZero<u16>>,
}

impl Operation for QueueConflicts {
    type Answer<'answer> = Single<QueueReport<BTreeMap<Occurrence, ConflictingMessage>>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, limit, after } = self;
        let limit = limit.unwrap_or(PAGE);
        let selection = after.map_or(Selection::Senders, |_| Selection::Sender);
        let page = async |connection: &mut PgConnection, schema: &Schema, queue: &str| {
            let messages = schema.queue(queue).conflicts(connection, limit, after).await?;
            Ok::<_, JobsError>(messages.into_iter().map(|message| (message.occurrence(), message)).collect::<BTreeMap<_, _>>())
        };
        let (report, failures) = target.run(run, host, selection, page).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueueResolve {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long, help = "UUID of the message from queue conflicts")]
    pub message: Uuid,
    #[arg(long, help = "Requeue the message with a new UUID or discard it")]
    pub resolution: ConflictResolution,
}

impl Operation for QueueResolve {
    type Answer<'answer> = Single<QueueReport<bool>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, message, resolution } = self;
        let (report, failures) = target.run(run, host, Selection::Sender, async |connection, schema, queue| schema.queue(queue).resolve_conflict(connection, message, resolution).await).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueueForget {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
}

impl Operation for QueueForget {
    type Answer<'answer> = Single<QueueReport<bool>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let (report, failures) = self.target.operate(run, host, async |run, queues, address, gone| Ok((queues.forget(run, address, gone).await?, Vec::new()))).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct QueueVersion {
    #[command(flatten)]
    #[serde(flatten)]
    pub target: QueueTarget,
    #[arg(long = "worker-version", help = "Worker version that will take started jobs")]
    pub version: String,
    #[arg(long, help = "For a stream, select the consumer group to route")]
    pub group: Option<String>,
}

impl Operation for QueueVersion {
    type Answer<'answer> = Single<QueueReport<u64>>;

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { target, version, group } = self;
        let route = async |connection: &mut PgConnection, schema: &Schema, queue: &str| match group.as_deref() {
            Some(group) => schema.stream(queue).group(group).route_to_version(connection, &version).await,
            None => schema.queue(queue).route_to_version(connection, &version).await,
        };
        let (report, failures) = target.run(run, host, Selection::Receiver, route).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DatabaseReport_of_{T}")]
#[schemars(extend("x-result" = stringify!(DatabaseReport)))]
pub struct DatabaseReport<T> {
    pub database: Database,
    pub result: T,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum QueueState {
    Activity(Box<QueueActivity>),
    Job(Option<JobStatus>),
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct QueueActivity {
    pub statistics: Statistics,
    pub open_work: Vec<OpenWork>,
    pub moving: Option<OpenMove>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct OpenMove {
    pub from: Option<Database>,
    pub to: Option<Database>,
    pub stage: MoveStage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MoveStage {
    Reserved,
    Closing,
    Frozen,
    Copied,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "QueueReport_of_{T}")]
#[schemars(extend("x-result" = stringify!(QueueReport)))]
pub struct QueueReport<T> {
    pub address: Address,
    pub databases: Vec<DatabaseReport<T>>,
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

async fn activity(target: QueueTarget, run: &Run, host: &Host) -> Result<(QueueReport<QueueState>, Vec<DeploymentError>), DeploymentError> {
    let observe = async |connection: &mut PgConnection, schema: &Schema, name: &str| {
        let (queue, origin) = (schema.queue(name), schema.identity(&mut *connection).await?);
        let residence = queue.find(&mut *connection).await?.map(|stored| stored.residence);
        let open_work = schema.open_work(&mut *connection).await?.into_iter().filter(|work| work.queue == name).collect::<Vec<_>>();
        Ok::<_, JobsError>((origin, residence, queue.statistics(connection).await?, open_work))
    };
    let (QueueReport { address, databases }, failures) = target.run(run, host, Selection::All, observe).await?;
    let origins = databases.iter().map(|DatabaseReport { database, result: (origin, ..) }| (*origin, database.clone())).collect::<BTreeMap<_, _>>();
    let databases = databases.into_iter().map(|DatabaseReport { database, result: (origin, residence, statistics, open_work) }| {
        let open = |stage, [from, to]: [Uuid; 2]| OpenMove { from: origins.get(&from).cloned(), to: origins.get(&to).cloned(), stage };
        let moving = residence.and_then(|residence| match residence {
            Residence::Reserved { source, .. } => Some(open(MoveStage::Reserved, [source, origin])),
            Residence::Closing { target, .. } => Some(open(MoveStage::Closing, [origin, target])),
            Residence::Frozen { target, .. } => Some(open(MoveStage::Frozen, [origin, target])),
            Residence::Copied { source, .. } => Some(open(MoveStage::Copied, [source, origin])),
            Residence::Stored { .. } | Residence::Remote { .. } => None,
        });
        DatabaseReport { database, result: QueueState::Activity(Box::new(QueueActivity { statistics, open_work, moving })) }
    });
    Ok((QueueReport { address, databases: databases.collect() }, failures))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    queue status: Read QueueStatus, "Read job status, queue counts, outboxes and workers";
    queue dead: Read QueueDead, "Find dead letters by job key or consumer group";
    queue replay: Change QueueReplay, "Replay a dead letter with its recorded steps";
    queue release: Change QueueRelease, "Release the specified dead letter occurrence for retention expiry";
    queue discard: Replace QueueDiscard, "Delete a dead letter and its recorded steps";
    queue cancel: Change QueueCancel, "Cancel an unfinished job or stream delivery";
    queue pause: Change QueuePause, "Pause or resume new leases";
    queue seek: Change QueueSeek, "Move a stream consumer group's position";
    queue conflicts: Read QueueConflicts, "List messages set aside in sending databases";
    queue resolve: Change QueueResolve, "Requeue or discard a message set aside by the outbox relay";
    queue forget: Replace QueueForget, "Give up a database that is gone for good, with the receipts it had, and keep what still waits for it";
    queue version: Change QueueVersion, "Assign started jobs to a worker version";
}
