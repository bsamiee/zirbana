use core::num::NonZero;
use std::collections::BTreeMap;

use serde_with::{As, DisplayFromStr};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind};
use zirbana_jobs::postgres::{ConflictResolution, ConflictingMessage};
use zirbana_jobs::{DeadLetter, DeadLetterCause, DeadLetterFilter, GroupChange, InitialPosition, JobStatus, JobsError, Occurrence, Replay};

use super::operations;
use crate::continuity::failover::reports::{ClusterStatus, Switchover};
use crate::state::work::continuity::Database;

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

    queue status: Read QueueStatus(queue: Queue, target) = |context| context.queue_activity(&queue) => QueueReport<QueueActivity>,
        "Read queue counts, outboxes, workers and an open move";

    queue job: Read QueueJob(queue: Queue, target) {
        #[arg(long, help = "UUID of the job or stream delivery")]
        job: Uuid,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| schema.queue(name).status(connection, job).await) => QueueReport<Option<JobStatus>>,
        "Read the state of one job or stream delivery";

    queue dead: Read QueueDead(queue: Queue, target) {
        #[arg(long, help = "Find dead letters by the job key or stream ordering key")]
        key: Option<String>,
        #[arg(long, help = "Read dead letters for this consumer group")]
        group: Option<String>,
        #[arg(long, help = "Filter by cause (cancelled, failed, attempts, expired, diverged or invalid)")]
        cause: Option<DeadLetterCause>,
        #[arg(long, value_name = "TIME/UUID", help = "Continue after this dead letter of the former page")]
        after: Option<Occurrence>,
        #[arg(long, default_value = "100", help = "Maximum dead letters to return")]
        limit: NonZero<u16>,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| {
        let filter = DeadLetterFilter { limit, cause, after, key: key.clone(), group: group.clone() };
        let letters = schema.queue(name).dead_letters(connection, filter).await?;
        Ok::<_, JobsError>(letters.into_iter().map(|letter| (letter.occurrence(), letter)).collect::<BTreeMap<_, _>>())
    }) => QueueReport<BTreeMap<Occurrence, DeadLetter>>, "Find dead letters by job key or consumer group";

    queue replay: Change QueueReplay(queue: Queue, target) {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| schema.queue(name).replay(connection, letter).await) => QueueReport<Replay>,
        "Replay a dead letter with its recorded steps";

    queue release: Change QueueRelease(queue: Queue, target) {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| schema.queue(name).release_dead(connection, letter).await) => QueueReport<bool>,
        "Release the specified dead letter occurrence for retention expiry";

    queue discard: Replace QueueDiscard(queue: Queue, target) {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| schema.queue(name).discard_dead(connection, letter).await) => QueueReport<bool>,
        "Delete a dead letter and its recorded steps";

    queue cancel: Change QueueCancel(queue: Queue, target) {
        #[arg(long, help = "UUID of the unfinished job to cancel")]
        job: Uuid,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| schema.queue(name).cancel(connection, job).await) => QueueReport<bool>,
        "Cancel an unfinished job or stream delivery";

    queue pause: Change QueuePause(queue: Queue, target) {
        #[arg(long, help = "Resume leasing new deliveries")]
        resume: bool,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| schema.queue(name).pause(connection, !resume).await) => QueueReport<bool>,
        "Pause or resume new leases";

    queue seek: Change QueueSeek(queue: Queue, target) {
        #[arg(long, help = "Consumer group whose position will move")]
        group: String,
        #[arg(long, help = "Read from start, end or a record position")]
        #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
        #[schemars(with = "String", description = "Start, end or an unsigned stream position")]
        position: InitialPosition,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| schema.stream(name).seek_group(connection, &group, position).await) => QueueReport<GroupChange>,
        "Move a stream consumer group's position";

    queue conflicts: Read QueueConflicts(queue: Queue, target) {
        #[arg(long, value_name = "TIME/UUID", help = "Continue after this message of the former page, in one sending database")]
        after: Option<Occurrence>,
        #[arg(long, default_value = "100", help = "Maximum conflicting messages to return per sending database")]
        limit: NonZero<u16>,
    } = |context| context.with_queue(&queue, after.map_or(Selection::Senders, |_| Selection::Sender), async |connection, schema, name| {
        let conflicts = schema.queue(name).conflicts(connection, limit, after).await?;
        Ok::<_, JobsError>(conflicts.into_iter().map(|message| (message.occurrence(), message)).collect::<BTreeMap<_, _>>())
    }) => QueueReport<BTreeMap<Occurrence, ConflictingMessage>>, "List messages set aside in sending databases";

    queue resolve: Change QueueResolve(queue: Queue, target) {
        #[arg(long, help = "UUID of the message from queue conflicts")]
        message: Uuid,
        #[arg(long, help = "Requeue the message with a new UUID or discard it")]
        resolution: ConflictResolution,
    } = |context| context.with_queue(&queue, Selection::Sender, async |connection, schema, name| schema.queue(name).resolve_conflict(connection, message, resolution).await) => QueueReport<bool>,
        "Requeue or discard a message set aside by the outbox relay";

    queue forget: Replace QueueForget(queue: Queue, target) = |context| context.forget_queue(&queue) => QueueReport<bool>,
        "Give up a database that is gone for good, with the receipts it had, and keep what still waits for it";

    queue version: Change QueueVersion(queue: Queue, target) {
        #[arg(long = "worker-version", help = "Worker version that will take started jobs")]
        version: String,
        #[arg(long, help = "For a stream, select the consumer group to route")]
        group: Option<String>,
    } = |context| context.with_queue(&queue, Selection::Receiver, async |connection, schema, name| {
        schema.queue(name).route_to_version(connection, &version, group.as_deref()).await
    }) => QueueReport<u64>,
        "Assign started jobs to a worker version";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::services::postgres::maintenance::Rebuilt;
pub use crate::services::postgres::queues::operator::{DatabaseReport, MoveStage, OpenMove, Queue, QueueActivity, QueueReport, Selection};
