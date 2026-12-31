use core::time::Duration;

use futures::{TryStreamExt, future::OptionFuture};
use jiff::{SignedDuration, Timestamp};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::{Connection, PgConnection, types::Json};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use super::ask;
use super::relay::{RETRY_INTERVAL, Reply};
use super::schema::{Contents, Installation, OpenMove, QueueDefinition, QueueStorage, Receiver, Schema, StoredQueue};
use crate::errors::JobsError;

// --- [VALUES] --------------------------------------------------------------------------

const FOLLOW_INTERVAL: Duration = Duration::from_millis(100);
const UNLIMITED: &str = "SELECT set_config('statement_timeout', '0', true), set_config('transaction_timeout', '0', true), set_config('idle_in_transaction_session_timeout', '0', true)";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STAGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Reserve,
    Freeze(Uuid),
    Copy(Uuid),
    Release(Uuid),
    Open(Uuid),
    Withdraw(Uuid),
    Thaw(Uuid),
    Settled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Obstacle {
    #[display("the source does not store it")]
    NotStored,
    #[display("the source stores it as another kind")]
    OtherKind,
    #[display("the target has records of its own under this name")]
    Taken,
    #[display("another move of it is unfinished")]
    Unfinished,
    #[display("its schedules would stop, as the target runs none")]
    SchedulesOff,
    #[display("its contents arrived at the target, and the move can only be finished")]
    Arrived,
    #[display("the source went back to a time before its contents were copied, and works beside the copy at the target")]
    Rewound,
}

impl Step {
    pub fn next(queue: &str, source: &Installation, target: &Installation) -> Result<Self, Obstacle> {
        let arriving = target.queues.get(queue);
        let arrival = arriving.and_then(|arriving| arriving.former.get(&source.origin)).copied();
        let (reserved, is_copied) = (arriving.and_then(|arriving| arriving.moving), arriving.is_some_and(StoredQueue::is_stored));
        let Some(held) = source.queues.get(queue).filter(|held| held.has_contents()) else {
            return match reserved {
                Some(OpenMove::Arriving { id, source: from }) if from == source.origin => Ok(if is_copied { Self::Open(id) } else { Self::Withdraw(id) }),
                None if is_copied && arrival.is_some() => Ok(Self::Settled),
                None | Some(OpenMove::Arriving { .. } | OpenMove::Departing { .. }) => Err(Obstacle::NotStored),
            };
        };
        let is_free = |arriving: &StoredQueue| {
            let is_former = |receiver: Uuid| receiver == source.origin || held.former.contains_key(&receiver);
            let sends_here = !arriving.is_stored() && arriving.definition.receiver().is_none_or(is_former) && arriving.definition.is_stream() == held.definition.is_stream();
            sends_here || !arriving.holds(Contents::Records)
        };
        match (held.moving, reserved) {
            (Some(OpenMove::Departing { id, .. }), _) if !held.is_stored() && arrival == Some(id) => Ok(Self::Release(id)),
            (Some(OpenMove::Arriving { .. }), _) => Err(Obstacle::Unfinished),
            (Some(OpenMove::Departing { target: receiver, .. }), _) if receiver != target.origin => Err(Obstacle::Unfinished),
            (_, Some(OpenMove::Arriving { source: from, .. })) if is_copied && from == source.origin => Err(Obstacle::Rewound),
            (_, Some(OpenMove::Departing { .. })) => Err(Obstacle::Unfinished),
            (_, Some(OpenMove::Arriving { source: from, .. })) if is_copied || from != source.origin => Err(Obstacle::Unfinished),
            _ if held.holds(Contents::Schedules) && source.runs_schedules && !target.runs_schedules => Err(Obstacle::SchedulesOff),
            (Some(OpenMove::Departing { id, .. }), Some(OpenMove::Arriving { id: reserved, .. })) if !held.is_stored() && id == reserved => Ok(Self::Copy(id)),
            (_, Some(OpenMove::Arriving { id, .. })) => Ok(Self::Freeze(id)),
            (_, None) => arriving.is_none_or(is_free).ok_or(Obstacle::Taken).map(|()| Self::Reserve),
        }
    }

    pub fn back(queue: &str, source: &Installation, target: &Installation) -> Result<Self, Obstacle> {
        let (held, arriving) = (source.queues.get(queue), target.queues.get(queue));
        let arrival = arriving.and_then(|arriving| arriving.former.get(&source.origin)).copied();
        let (reserved, is_copied) = (arriving.and_then(|arriving| arriving.moving), arriving.is_some_and(StoredQueue::is_stored));
        let is_taken = is_copied && reserved.is_none() && arriving.is_some_and(|arriving| arriving.holds(Contents::Records));
        let is_frozen = held.is_some_and(|held| !held.is_stored());
        match (held.and_then(|held| held.moving), reserved) {
            (_, Some(OpenMove::Arriving { id, source: from })) if from == source.origin => (!is_copied).ok_or(Obstacle::Arrived).map(|()| Self::Withdraw(id)),
            (Some(OpenMove::Departing { id, .. }), _) if is_frozen && arrival == Some(id) => Err(Obstacle::Arrived),
            (Some(OpenMove::Departing { id, target: receiver }), _) if receiver == target.origin => (!(is_frozen && is_taken)).ok_or(Obstacle::Taken).map(|()| Self::Thaw(id)),
            (..) => Ok(Self::Settled),
        }
    }
}

// --- [CONTENTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Holdings {
    pub unfinished: u64,
    pub dead_letters: u64,
    pub finished: u64,
    pub steps: u64,
    pub signals: u64,
    pub keys: u64,
    pub schedules: u64,
    pub receipts: u64,
    pub records: u64,
    pub groups: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Losses {
    pub finished: u64,
    pub dead_letters: u64,
    pub signals: u64,
    pub records: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LiveLease {
    pub job: Uuid,
    pub delivery: Uuid,
    pub group: Option<String>,
    pub version: Option<String>,
    pub process: Option<String>,
    pub release: Option<String>,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub remaining: SignedDuration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Preview {
    pub holdings: Holdings,
    pub losses: Losses,
    pub leases: Vec<LiveLease>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub next: Result<Step, Obstacle>,
    pub preview: Option<Preview>,
}

// --- [MOVES]

#[derive(Debug)]
pub struct Home<'connection> {
    pub connection: &'connection mut PgConnection,
    pub schema: &'connection Schema,
}

impl Home<'_> {
    pub async fn preview(&mut self, QueueDefinition { name, location: QueueStorage { retention, stream }, .. }: &QueueDefinition<QueueStorage>) -> Result<Preview, JobsError> {
        let max_bytes = stream.and_then(|stream| stream.max_bytes).map(|bytes| i64::try_from(bytes.get()).unwrap_or(i64::MAX));
        Ok(ask!(
            self.schema,
            &mut *self.connection,
            "json_build_object('holdings', jobs.holdings($1), 'losses', jobs.losses($1, $2, $3), 'leases', array(SELECT jobs.live_leases($1)))",
            name,
            retention.get(),
            max_bytes
        ))
    }

    pub async fn follows_standbys(&mut self) -> Result<bool, JobsError> {
        Ok(ask!(
            self.schema,
            &mut *self.connection,
            "pg_has_role('pg_read_all_stats', 'USAGE') OR pg_has_role('pg_read_all_stats', 'MEMBER WITH ADMIN OPTION') OR NOT EXISTS (
                SELECT FROM pg_catalog.pg_stat_replication r
                WHERE r.state IS NULL AND NOT EXISTS (SELECT FROM pg_catalog.pg_replication_slots s WHERE s.active_pid = r.pid AND s.slot_type = 'logical'))"
        ))
    }

    async fn reach_standbys(&mut self, until: Instant) -> Result<(), Halt> {
        let committed: String = ask!(self.schema, &mut *self.connection, "pg_current_wal_flush_lsn()");
        loop {
            let behind: Vec<String> = ask!(self.schema, &mut *self.connection, "jobs.standbys_behind($1::pg_lsn)", &committed);
            match behind {
                behind if behind.is_empty() => break Ok(()),
                behind if Instant::now() >= until => break Err(Blocker::Standbys(behind).into()),
                _ => sleep(FOLLOW_INTERVAL).await,
            }
        }
    }

    async fn deliver(&mut self, target: &mut Home<'_>, destination: &str, name: &str) -> Result<(), JobsError> {
        let schema = self.schema;
        let begun: Timestamp = ask!(schema, &mut *self.connection, "clock_timestamp()");
        while self.is_waiting(name, destination, begun).await? {
            if schema.elect_relay(&mut *self.connection, destination).await? {
                let drained = self.drain(target, destination, name, begun).await;
                let resigned = schema.resign_relay(&mut *self.connection, destination).await;
                drained.and(resigned.map(drop))?;
            } else {
                sleep(RETRY_INTERVAL).await;
            }
        }
        Ok(())
    }

    async fn drain(&mut self, target: &mut Home<'_>, destination: &str, name: &str, begun: Timestamp) -> Result<(), JobsError> {
        let mut reply = None;
        while self.is_waiting(name, destination, begun).await? {
            let exchanged = self.schema.exchange(&mut *self.connection, (target.schema, &mut *target.connection), destination, reply.as_ref()).await?;
            exchanged.as_ref().and_then(|next| next.unserved(destination, |queue| queue == name)).map_or(Ok(()), Err)?;
            sleep(exchanged.as_ref().map_or_default(Reply::pause)).await;
            reply = exchanged.or(reply);
        }
        Ok(())
    }

    async fn is_waiting(&mut self, name: &str, destination: &str, begun: Timestamp) -> Result<bool, JobsError> {
        Ok(ask!(
            self.schema,
            &mut *self.connection,
            "EXISTS (SELECT FROM jobs.queue q JOIN jobs.outbox o ON o.queue = q.name AND o.sent_at <= $3 AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL
                     WHERE q.name = $1 AND q.destination = $2 AND q.moving IS NULL)",
            name,
            destination,
            jiff_sqlx::Timestamp::from(begun)
        ))
    }
}

#[derive(Debug)]
pub struct Move<'connection> {
    pub source: Home<'connection>,
    pub target: Home<'connection>,
    pub former: &'connection str,
    pub destination: &'connection str,
    pub definition: &'connection QueueDefinition<QueueStorage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    Leases(Vec<LiveLease>),
    Standbys(Vec<String>),
}

#[derive(derive_more::From)]
enum Halt {
    Blocked(Blocker),
    Failed(JobsError),
}

impl<'connection> Move<'connection> {
    pub async fn review(&mut self) -> Result<Review, JobsError> {
        let (definition, [source, target]) = (self.definition, self.observe().await?);
        let home = holder(&definition.name, [(&mut self.source, &source), (&mut self.target, &target)]);
        let preview = OptionFuture::from(home.map(|home| home.preview(definition))).await.transpose()?;
        Ok(Review { next: next(definition, &source, &target), preview })
    }

    pub async fn run(&mut self, within: Duration) -> Result<Result<Arrival<'_, 'connection>, Blocker>, JobsError> {
        match self.arrive(Instant::now() + within).await {
            Ok((id, receiver)) => Ok(Ok(Arrival { moving: self, id, receiver })),
            Err(Halt::Blocked(blocker)) => Ok(Err(blocker)),
            Err(Halt::Failed(failure)) => Err(failure),
        }
    }

    pub async fn give_up(&mut self) -> Result<bool, JobsError> {
        let mut is_undone = false;
        loop {
            let ([source, target], name) = (self.observe().await?, self.definition.name.as_str());
            is_undone |= match Step::back(name, &source, &target).map_err(|obstacle| self.refused(obstacle))? {
                Step::Withdraw(id) => self.withdraw(id).await?,
                Step::Thaw(id) => ask!(self.source.schema, &mut *self.source.connection, "jobs.thaw_queue($1, $2)", name, id),
                Step::Reserve | Step::Freeze(_) | Step::Copy(_) | Step::Release(_) | Step::Open(_) | Step::Settled => break Ok(is_undone),
            };
        }
    }

    fn refused(&self, obstacle: Obstacle) -> JobsError { JobsError::MoveRefused { queue: self.definition.name.clone(), obstacle } }

    async fn observe(&mut self) -> Result<[Installation; 2], JobsError> {
        let (Home { connection: source, schema: sending }, Home { connection: target, schema: receiving }) = (&mut self.source, &mut self.target);
        let name = Some(self.definition.name.as_str());
        let (source, target) = tokio::join!(sending.installation(source, name), receiving.installation(target, name));
        Ok([source?, target?])
    }

    // --- [STEPS]

    async fn arrive(&mut self, until: Instant) -> Result<(Option<Uuid>, Receiver), Halt> {
        let (definition, mut repeated) = (self.definition, None);
        let name = definition.name.as_str();
        loop {
            let [source, target] = self.observe().await?;
            let step = next(definition, &source, &target).and_then(|step| (repeated != Some(step)).ok_or(Obstacle::Unfinished).map(|()| step)).map_err(|obstacle| self.refused(obstacle))?;
            let is_taken = match step {
                Step::Reserve => {
                    let Receiver { origin, former } = source.receiver(name);
                    let former = former.into_iter().collect::<Vec<_>>();
                    ask!(self.target.schema, &mut *self.target.connection, "jobs.reserve_queue($1, $2, $3, $4)", name, definition.location.stream.is_some(), origin, former)
                }
                Step::Freeze(id) => {
                    self.target.schema.retire_partitions(&mut *self.target.connection).await?;
                    self.freeze(id, target.origin, until).await?
                }
                Step::Copy(id) => {
                    self.source.reach_standbys(until).await?;
                    self.copy(id).await?
                }
                Step::Release(id) => {
                    self.target.reach_standbys(until).await?;
                    ask!(self.source.schema, &mut *self.source.connection, "jobs.release_queue($1, $2)", name, id)
                }
                Step::Withdraw(id) => self.withdraw(id).await?,
                Step::Open(id) => break Ok((Some(id), target.receiver(name))),
                Step::Thaw(_) | Step::Settled => break Ok((None, target.receiver(name))),
            };
            repeated = (!is_taken).then_some(step);
        }
    }

    async fn withdraw(&mut self, id: Uuid) -> Result<bool, JobsError> {
        Ok(ask!(self.target.schema, &mut *self.target.connection, "jobs.withdraw_reservation($1, $2, $3)", &self.definition.name, id, self.former))
    }

    async fn freeze(&mut self, id: Uuid, receiver: Uuid, until: Instant) -> Result<bool, Halt> {
        let name = &self.definition.name;
        loop {
            let leases: Option<Vec<LiveLease>> = ask!(self.source.schema, &mut *self.source.connection, "jobs.freeze_queue($1, $2, $3, $4)", name, id, self.destination, receiver);
            match leases {
                None => break Ok(false),
                Some(leases) if leases.is_empty() => break Ok(true),
                Some(leases) if Instant::now() >= until => break Err(Blocker::Leases(leases).into()),
                Some(_) => sleep(RETRY_INTERVAL).await,
            }
        }
    }

    async fn copy(&mut self, id: Uuid) -> Result<bool, JobsError> {
        let (source, target, definition) = (self.source.schema, self.target.schema, self.definition);
        let mut reading = self.source.connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY").await?;
        sqlx::query(UNLIMITED).execute(&mut *reading).await?;
        let departure: Option<Box<RawValue>> = ask!(source, &mut *reading, "jobs.departure($1, $2)", &definition.name, id);
        let Some(departure) = departure else { return Ok(false) };
        let mut writing = self.target.connection.begin().await?;
        sqlx::query(UNLIMITED).execute(&mut *writing).await?;
        let prepared = sqlx::query_as::<_, (Option<String>, Option<i32>)>(target.sql("SELECT shift::text, stream FROM jobs.prepare_arrival($1, $2, $3::json)"));
        let (Some(shift), stream) = prepared.bind(Json(definition)).bind(id).bind(departure.get()).fetch_one(&mut *writing).await? else { return Ok(false) };
        let departing = sqlx::query_as::<_, (String, String, String)>(source.sql("SELECT relation, columns, query FROM jobs.departing_rows($1, $2::interval, $3)"));
        for (relation, columns, query) in departing.bind(&definition.name).bind(shift).bind(stream).fetch_all(&mut *reading).await? {
            let mut arriving = writing.copy_in_raw(&format!("COPY {} ({columns}) FROM STDIN (FORMAT binary)", target.relation(&relation))).await?;
            let mut rows = reading.copy_out_raw(&format!("COPY ({query}) TO STDOUT (FORMAT binary)")).await?;
            while let Some(chunk) = rows.try_next().await? {
                arriving.send(chunk).await?;
            }
            arriving.finish().await?;
        }
        let IgnoredAny = ask!(target, &mut *writing, "jobs.complete_arrival($1, $2::json)", Json(definition), departure.get());
        writing.commit().await?;
        reading.commit().await?;
        Ok(true)
    }
}

// --- [ARRIVALS]

#[derive(Debug)]
#[must_use = "the target gives no leases until `open`"]
pub struct Arrival<'moving, 'connection> {
    moving: &'moving mut Move<'connection>,
    id: Option<Uuid>,
    receiver: Receiver,
}

impl Arrival<'_, '_> {
    pub async fn redirect(&mut self, mut sender: Home<'_>) -> Result<bool, JobsError> {
        let (Move { target, destination, definition: QueueDefinition { name, .. }, .. }, Receiver { origin, former }) = (&mut *self.moving, &self.receiver);
        let former = former.iter().copied().collect::<Vec<_>>();
        let is_changed = ask!(sender.schema, &mut *sender.connection, "jobs.redirect($1, $2, $3, $4)", name, *destination, origin, former);
        sender.deliver(target, destination, name).await?;
        Ok(is_changed)
    }

    pub async fn open(self) -> Result<Holdings, JobsError> {
        let Self { moving: Move { source, target, destination, definition: QueueDefinition { name, .. }, .. }, id, receiver: Receiver { origin, former } } = self;
        let IgnoredAny = ask!(
            source.schema,
            &mut *source.connection,
            "(SELECT jobs.redirect(q.name, $2, $3, $4) FROM jobs.queue q WHERE q.name = $1 AND NOT q.stored AND q.moving IS NULL AND q.receiver = ANY($4))",
            name,
            *destination,
            origin,
            former.into_iter().collect::<Vec<_>>()
        );
        source.deliver(target, destination, name).await?;
        let holdings = ask!(target.schema, &mut *target.connection, "jobs.holdings($1)", name);
        let IgnoredAny = ask!(target.schema, &mut *target.connection, "jobs.finish_move($1, $2)", name, id);
        Ok(holdings)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn holder<End>(queue: &str, [(source, departing), (target, arriving)]: [(End, &Installation); 2]) -> Option<End> {
    let place = |installation: &Installation| installation.queues.get(queue).map(|stored| (stored.is_stored(), stored.moving));
    match (place(departing), place(arriving)) {
        (Some((true, None | Some(OpenMove::Departing { .. }))), _) => Some(source),
        (_, Some((true, None | Some(OpenMove::Arriving { .. })))) => Some(target),
        (Some((false, Some(OpenMove::Departing { .. }))), _) => Some(source),
        (..) => None,
    }
}

fn next(definition: &QueueDefinition<QueueStorage>, source: &Installation, target: &Installation) -> Result<Step, Obstacle> {
    let is_same_kind = |held: &StoredQueue| !held.has_contents() || held.definition.is_stream() == definition.location.stream.is_some();
    source.queues.get(&definition.name).is_none_or(is_same_kind).ok_or(Obstacle::OtherKind)?;
    Step::next(&definition.name, source, target)
}
