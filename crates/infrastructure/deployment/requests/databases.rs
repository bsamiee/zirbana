use core::num::NonZero;
use std::collections::BTreeMap;

use serde_with::{As, DisplayFromStr};
use sqlx::PgConnection;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{ConflictResolution, ConflictingMessage};
use zirbana_jobs::{DeadLetter, DeadLetterCause, DeadLetterFilter, GroupChange, InitialPosition, JobStatus, JobsError, Occurrence, Replay};

use super::{Open, operations};
use crate::continuity::failover::reports::{ClusterStatus, Switchover};
use crate::definition::target::Target;
use crate::host::{Host, Run};
use crate::state::work::continuity::Database;
use crate::{Context, DeploymentError};

// --- [VALUES] --------------------------------------------------------------------------

const PAGE: NonZero<u16> = const { NonZero::new(100).unwrap() };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct QueuePlace {
    pub(super) address: Address,
    pub(super) environment: Target,
    pub(super) database: Option<Database>,
}

impl Open for QueuePlace {
    type Opened<'run> = Queue<'run>;

    async fn open<T>(&self, run: &Run, host: &Host, work: impl AsyncFnOnce(Self::Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { address, environment, database } = self;
        environment.open(run, host, async |context| work(Queue { context, address, database: database.as_ref() }).await).await
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Queue<'run> {
    context: &'run Context<'run>,
    address: &'run Address,
    database: Option<&'run Database>,
}

impl Queue<'_> {
    async fn ask<T>(self, selection: Selection, question: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>) -> Result<(QueueReport<T>, Vec<DeploymentError>), DeploymentError> {
        self.context.with_queue(self.address, self.database, selection, question).await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    database status: Read DatabaseServers(environment) {
        #[arg(help = "The PostgreSQL instance, such as main")]
        instance: Name,
    } = |operator| operator.database_servers(&instance) => ClusterStatus, "Show which server of a PostgreSQL instance writes, how far each standby is, and what past failovers lost";

    database promote: Change PromoteStandby(environment) {
        #[arg(help = "The PostgreSQL instance, such as main")]
        instance: Name,
        #[arg(long, help = "The machine that is to write, such as machine:web2. Only for a writer that still answers. Otherwise the standby with the most of its log takes over")]
        to: Option<Id<{ Kind::Machine }>>,
        #[arg(long, value_name = "SIZE")]
        #[arg(help = "Accept that a lost writer takes up to this much of its log with it, such as `16 MB`. Defaults to the `failover` of the instance")]
        max_lag: Option<Size>,
        #[arg(long, help = "Fence the former writer and promote the standby")]
        apply: bool,
    } = |operator| operator.switch_over(&instance, to.as_ref(), max_lag.map(|Size(bytes)| bytes.get()), apply) => Switchover,
        "Show which standby can take over, or fence the writer and promote that standby";

    reindex: Change Reindex(target) {
        #[arg(long, value_name = "INSTANCE/NAME", help = "Rebuild those of one database, such as main/shop_db")]
        database: Option<Database>,
    } = |context| context.rebuild_indexes(database.as_ref()) => Rebuilt, "Rebuild the PostgreSQL indexes built before an update of their extension, beside reads and writes";

    queue status: Read QueueStatus(queue) = |queue| queue.context.queue_activity(queue.address, queue.database) => QueueReport<QueueActivity>,
        "Read queue counts, outboxes, workers and an open move";

    queue job: Read QueueJob(queue) {
        #[arg(long, help = "UUID of the job or stream delivery")]
        job: Uuid,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.queue(name).status(connection, job).await) => QueueReport<Option<JobStatus>>,
        "Read the state of one job or stream delivery";

    queue dead: Read QueueDead(queue) {
        #[arg(long, help = "Find dead letters by the job key or stream ordering key")]
        key: Option<String>,
        #[arg(long, help = "Read dead letters for this consumer group")]
        group: Option<String>,
        #[arg(long, help = "Filter by cause (cancelled, failed, attempts, expired, diverged or invalid)")]
        cause: Option<DeadLetterCause>,
        #[arg(long, value_name = "TIME/UUID", help = "Continue after this dead letter of the former page")]
        after: Option<Occurrence>,
        #[arg(long, help = "Maximum dead letters to return. Defaults to 100")]
        limit: Option<NonZero<u16>>,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| {
        let filter = DeadLetterFilter { limit: limit.unwrap_or(PAGE), cause, after, key: key.clone(), group: group.clone() };
        let letters = schema.queue(name).dead_letters(connection, filter).await?;
        Ok::<_, JobsError>(letters.into_iter().map(|letter| (letter.occurrence(), letter)).collect::<BTreeMap<_, _>>())
    }) => QueueReport<BTreeMap<Occurrence, DeadLetter>>, "Find dead letters by job key or consumer group";

    queue replay: Change QueueReplay(queue) {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.queue(name).replay(connection, letter).await) => QueueReport<Replay>,
        "Replay a dead letter with its recorded steps";

    queue release: Change QueueRelease(queue) {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.queue(name).release_dead(connection, letter).await) => QueueReport<bool>,
        "Release the specified dead letter occurrence for retention expiry";

    queue discard: Replace QueueDiscard(queue) {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.queue(name).discard_dead(connection, letter).await) => QueueReport<bool>,
        "Delete a dead letter and its recorded steps";

    queue cancel: Change QueueCancel(queue) {
        #[arg(long, help = "UUID of the unfinished job to cancel")]
        job: Uuid,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.queue(name).cancel(connection, job).await) => QueueReport<bool>,
        "Cancel an unfinished job or stream delivery";

    queue pause: Change QueuePause(queue) {
        #[arg(long, help = "Resume leasing new deliveries")]
        resume: bool,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.queue(name).pause(connection, !resume).await) => QueueReport<bool>, "Pause or resume new leases";

    queue seek: Change QueueSeek(queue) {
        #[arg(long, help = "Consumer group whose position will move")]
        group: String,
        #[arg(long, help = "Read from start, end or a record position")]
        #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
        #[schemars(with = "String", description = "Start, end or an unsigned stream position")]
        position: InitialPosition,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.stream(name).seek_group(connection, &group, position).await) => QueueReport<GroupChange>,
        "Move a stream consumer group's position";

    queue conflicts: Read QueueConflicts(queue) {
        #[arg(long, value_name = "TIME/UUID", help = "Continue after this message of the former page, in one sending database")]
        after: Option<Occurrence>,
        #[arg(long, help = "Maximum conflicting messages to return per sending database. Defaults to 100")]
        limit: Option<NonZero<u16>>,
    } = |queue| queue.ask(after.map_or(Selection::Senders, |_| Selection::Sender), async |connection, schema, name| {
        let conflicts = schema.queue(name).conflicts(connection, limit.unwrap_or(PAGE), after).await?;
        Ok::<_, JobsError>(conflicts.into_iter().map(|message| (message.occurrence(), message)).collect::<BTreeMap<_, _>>())
    }) => QueueReport<BTreeMap<Occurrence, ConflictingMessage>>, "List messages set aside in sending databases";

    queue resolve: Change QueueResolve(queue) {
        #[arg(long, help = "UUID of the message from queue conflicts")]
        message: Uuid,
        #[arg(long, help = "Requeue the message with a new UUID or discard it")]
        resolution: ConflictResolution,
    } = |queue| queue.ask(Selection::Sender, async |connection, schema, name| schema.queue(name).resolve_conflict(connection, message, resolution).await) => QueueReport<bool>,
        "Requeue or discard a message set aside by the outbox relay";

    queue forget: Replace QueueForget(queue) = |queue| queue.context.forget_queue(queue.address, queue.database) => QueueReport<bool>,
        "Give up a database that is gone for good, with the receipts it had, and keep what still waits for it";

    queue version: Change QueueVersion(queue) {
        #[arg(long = "worker-version", help = "Worker version that will take started jobs")]
        version: String,
        #[arg(long, help = "For a stream, select the consumer group to route")]
        group: Option<String>,
    } = |queue| queue.ask(Selection::Receiver, async |connection, schema, name| schema.queue(name).route_to_version(connection, &version, group.as_deref()).await) => QueueReport<u64>,
        "Assign started jobs to a worker version";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::services::postgres::indexes::Rebuilt;
pub use crate::services::postgres::queues::operator::{DatabaseReport, MoveStage, OpenMove, QueueActivity, QueueReport, Selection};
