#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a request that takes no option")]

use core::num::NonZero;
use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_with::{As, DisplayFromStr};
use sqlx::PgConnection;
use uuid::Uuid;
use zirbana::reference::{Address, LOCAL};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::postgres::{ConflictResolution, ConflictingMessage};
use zirbana_jobs::{DeadLetter, DeadLetterCause, DeadLetterFilter, GroupChange, InitialPosition, JobStatus, JobsError, Occurrence, Replay};

use super::{Arguments, At, Declaration, Partial, Unary, operations, request};
use crate::definition::disclosure::Printable;
use crate::definition::target::Target;
use crate::state::work::continuity::Database;
use crate::{Context, DeploymentError};

// --- [VALUES] --------------------------------------------------------------------------

const PAGE: NonZero<u16> = const { NonZero::new(100).unwrap() };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CALLS]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OnQueue<Call: clap::Args> {
    #[arg(help = "Queue or stream address, such as queue:orders or app:shop/stream:events")]
    pub address: Address,
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(long, value_name = "INSTANCE/NAME", help = "One of the databases that hold it, such as main/shop_db")]
    pub database: Option<Database>,
    #[command(flatten)]
    #[serde(flatten)]
    pub call: Call,
}

#[expect(async_fn_in_trait, reason = "A call runs in the transaction of its caller, on the thread that opened it")]
pub impl(crate) trait QueueCall: clap::Args + DeserializeOwned + JsonSchema + 'static {
    type Result: Serialize + JsonSchema + Printable;

    async fn ask(self, context: &Context<'_>, address: &Address, database: Option<&Database>) -> Result<(QueueReport<Self::Result>, Vec<DeploymentError>), DeploymentError>;
}

impl<Call: QueueCall> Arguments for OnQueue<Call> {
    type On = Target;

    fn on(&self) -> Target { self.environment.clone() }
}

impl<Call: QueueCall> Unary for OnQueue<Call>
where Self: Declaration
{
    type Answer = Partial<QueueReport<Call::Result>>;

    async fn answer(self, context: At<'_, Self>) -> Result<Self::Answer, DeploymentError> { self.call.ask(context, &self.address, self.database.as_ref()).await.map(Into::into) }
}

macro_rules! calls {
    ($($call:ident { $($(#[$($rule:tt)+])* $field:ident: $type:ty,)+ } -> $result:ty = $selection:expr => $part:ident.$method:ident($($value:expr),+) $(by $key:path)?;)+) => {$(
        #[request]
        pub struct $call { $($(#[$($rule)+])* pub $field: $type,)+ }

        impl QueueCall for $call {
            type Result = $result;

            async fn ask(self, context: &Context<'_>, address: &Address, database: Option<&Database>) -> Result<(QueueReport<$result>, Vec<DeploymentError>), DeploymentError> {
                let Self { $($field),+ } = self;
                let calling = async |connection: &mut PgConnection, schema: &Schema, name: &str| {
                    let result = schema.$part(name).$method(connection, $($value),+).await?;
                    $(let result = result.into_iter().map(|item| ($key(&item), item)).collect();)?
                    Ok::<$result, JobsError>(result)
                };
                context.with_queue(address, database, $selection, calling).await
            }
        }
    )+};
}

// --- [QUEUES]

#[request]
#[expect(clippy::empty_structs_with_brackets, reason = "A request decodes from a JSON object, which a unit struct refuses")]
pub struct QueueStatus {}

impl QueueCall for QueueStatus {
    type Result = QueueActivity;

    async fn ask(self, context: &Context<'_>, address: &Address, database: Option<&Database>) -> Result<(QueueReport<QueueActivity>, Vec<DeploymentError>), DeploymentError> {
        context.queue_activity(address, database).await
    }
}

#[request]
#[expect(clippy::empty_structs_with_brackets, reason = "A request decodes from a JSON object, which a unit struct refuses")]
pub struct QueueForget {}

impl QueueCall for QueueForget {
    type Result = bool;

    async fn ask(self, context: &Context<'_>, address: &Address, database: Option<&Database>) -> Result<(QueueReport<bool>, Vec<DeploymentError>), DeploymentError> {
        context.forget_queue(address, database).await.map(|report| (report, Vec::new()))
    }
}

calls! {
    QueuePause {
        #[arg(long, help = "Resume leasing new deliveries")]
        #[serde(default)]
        resume: bool,
    } -> bool = Selection::Receiver => queue.pause(!resume);

    QueueVersion {
        #[arg(long = "worker-version", help = "Worker version that will take started jobs")]
        version: String,
        #[arg(long, help = "For a stream, select the consumer group to route")]
        group: Option<String>,
    } -> u64 = Selection::Receiver => queue.route_to_version(&version, group.as_deref());

    QueueSeek {
        #[arg(long, help = "Consumer group whose position will move")]
        group: String,
        #[arg(long, help = "Read from start, end or a record position")]
        #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
        #[schemars(with = "String", description = "Start, end or an unsigned stream position")]
        position: InitialPosition,
    } -> GroupChange = Selection::Receiver => stream.seek_group(&group, position);
}

// --- [JOBS]

calls! {
    QueueJob {
        #[arg(long, help = "UUID of the job or stream delivery")]
        job: Uuid,
    } -> Option<JobStatus> = Selection::Receiver => queue.status(job);

    QueueCancel {
        #[arg(long, help = "UUID of the unfinished job to cancel")]
        job: Uuid,
    } -> bool = Selection::Receiver => queue.cancel(job);
}

// --- [DEAD_LETTERS]

calls! {
    QueueDead {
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
    } -> BTreeMap<Occurrence, DeadLetter> = Selection::Receiver =>
        queue.dead_letters(DeadLetterFilter { limit: limit.unwrap_or(PAGE), cause, after, key: key.clone(), group: group.clone() }) by DeadLetter::occurrence;

    QueueReplay {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } -> Replay = Selection::Receiver => queue.replay(letter);

    QueueRelease {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } -> bool = Selection::Receiver => queue.release_dead(letter);

    QueueDiscard {
        #[arg(long, value_name = "TIME/UUID", help = "The dead letter, as queue dead names it")]
        letter: Occurrence,
    } -> bool = Selection::Receiver => queue.discard_dead(letter);
}

// --- [SENDERS]

calls! {
    QueueConflicts {
        #[arg(long, value_name = "TIME/UUID", help = "Continue after this message of the former page, in one sending database")]
        after: Option<Occurrence>,
        #[arg(long, help = "Maximum conflicting messages to return per sending database. Defaults to 100")]
        limit: Option<NonZero<u16>>,
    } -> BTreeMap<Occurrence, ConflictingMessage> = after.map_or(Selection::Senders, |_| Selection::Sender) =>
        queue.conflicts(limit.unwrap_or(PAGE), after) by ConflictingMessage::occurrence;

    QueueResolve {
        #[arg(long, help = "UUID of the message from queue conflicts")]
        message: Uuid,
        #[arg(long, help = "Requeue the message with a new UUID or discard it")]
        resolution: ConflictResolution,
    } -> bool = Selection::Sender => queue.resolve_conflict(message, resolution);
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    queue status: Read OnQueue<QueueStatus>, "Read queue counts, outboxes, workers and an open move";
    queue job: Read OnQueue<QueueJob>, "Read the state of one job or stream delivery";
    queue dead: Read OnQueue<QueueDead>, "Find dead letters by job key or consumer group";
    queue replay: Change OnQueue<QueueReplay>, "Replay a dead letter with its recorded steps";
    queue release: Change OnQueue<QueueRelease>, "Release the specified dead letter occurrence for retention expiry";
    queue discard: Replace OnQueue<QueueDiscard>, "Delete a dead letter and its recorded steps";
    queue cancel: Change OnQueue<QueueCancel>, "Cancel an unfinished job or stream delivery";
    queue pause: Change OnQueue<QueuePause>, "Pause or resume new leases";
    queue seek: Change OnQueue<QueueSeek>, "Move a stream consumer group's position";
    queue conflicts: Read OnQueue<QueueConflicts>, "List messages set aside in sending databases";
    queue resolve: Change OnQueue<QueueResolve>, "Requeue or discard a message set aside by the outbox relay";
    queue forget: Replace OnQueue<QueueForget>, "Give up a database that is gone for good, with the receipts it had, and keep what still waits for it";
    queue version: Change OnQueue<QueueVersion>, "Assign started jobs to a worker version";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::services::postgres::queues::operator::{DatabaseReport, MoveStage, OpenMove, QueueActivity, QueueReport, Selection};
