use core::time::Duration;
use std::io::ErrorKind;

use futures::{TryStreamExt, future::OptionFuture};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::{Connection, PgConnection, PgExecutor, types::Json};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use super::relay::Reply;
use super::schema::{Contents, Installation, QueueDefinition, QueueStorage, Receiver, Schema, Stage, StoredQueue};
use super::{RETRY_INTERVAL, ask};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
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
    pub fn next(queue: &str, is_stream: bool, source: &Installation, target: &Installation) -> Result<Self, Obstacle> {
        let (held, arriving) = (source.queues.get(queue).filter(|held| held.has_contents()), target.queues.get(queue));
        let arrival = arriving.and_then(|arriving| arriving.former.get(&source.origin)).copied();
        match (held, arriving.map(|arriving| (arriving.stage, arriving.route))) {
            (None, Some((Stage::Reserved(from), id))) if from == source.origin => Ok(Self::Withdraw(id)),
            (None, Some((Stage::Arrived(from), id))) if from == source.origin => Ok(Self::Open(id)),
            (None, Some((Stage::Serving, _))) if arrival.is_some() => Ok(Self::Settled),
            (None, _) => Err(Obstacle::NotStored),
            (Some(held), _) if held.definition.is_stream() != is_stream => Err(Obstacle::OtherKind),
            (Some(StoredQueue { stage: Stage::Frozen(_), route, .. }), _) if arrival == Some(*route) && arriving.is_some_and(StoredQueue::has_contents) => Ok(Self::Release(*route)),
            (Some(StoredQueue { stage: Stage::Arrived(_), .. }), _) => Err(Obstacle::Unfinished),
            (Some(StoredQueue { stage: Stage::Closing(receiver) | Stage::Frozen(receiver), .. }), _) if *receiver != target.origin => Err(Obstacle::Unfinished),
            (Some(held), _) if arrival > Some(held.route) => Err(Obstacle::Rewound),
            (Some(_), Some((Stage::Arrived(_) | Stage::Closing(_) | Stage::Frozen(_), _))) => Err(Obstacle::Unfinished),
            (Some(_), Some((Stage::Reserved(from), _))) if from != source.origin => Err(Obstacle::Unfinished),
            (Some(held), _) if held.holds(Contents::Schedules) && source.runs_schedules && !target.runs_schedules => Err(Obstacle::SchedulesOff),
            (Some(StoredQueue { stage: Stage::Frozen(_), route, .. }), Some((Stage::Reserved(_), id))) if *route == id => Ok(Self::Copy(id)),
            (Some(_), Some((Stage::Reserved(_), id))) => Ok(Self::Freeze(id)),
            (Some(held), None | Some((Stage::Sending(_) | Stage::Serving, _))) => {
                let is_former = |receiver: Uuid| receiver == source.origin || held.former.contains_key(&receiver);
                let sends_here = |arriving: &StoredQueue| matches!(arriving.stage, Stage::Sending(receiver) if receiver.is_none_or(is_former)) && arriving.definition.is_stream() == is_stream;
                arriving.is_none_or(|arriving| sends_here(arriving) || !arriving.holds(Contents::Records)).ok_or(Obstacle::Taken).map(|()| Self::Reserve)
            }
        }
    }

    pub fn back(queue: &str, source: &Installation, target: &Installation) -> Result<Self, Obstacle> {
        let (held, arriving) = (source.queues.get(queue), target.queues.get(queue));
        let arrival = arriving.and_then(|arriving| arriving.former.get(&source.origin)).copied();
        match (held.map(|held| (held.stage, held.route)), arriving) {
            (_, Some(StoredQueue { stage: Stage::Reserved(from), route, .. })) if *from == source.origin => Ok(Self::Withdraw(*route)),
            (_, Some(StoredQueue { stage: Stage::Arrived(from), .. })) if *from == source.origin => Err(Obstacle::Arrived),
            (Some((Stage::Frozen(_), id)), _) if arrival == Some(id) => Err(Obstacle::Arrived),
            (Some((Stage::Frozen(receiver), _)), Some(taken @ StoredQueue { stage: Stage::Serving, .. })) if receiver == target.origin && taken.holds(Contents::Records) => Err(Obstacle::Taken),
            (Some((Stage::Closing(receiver) | Stage::Frozen(receiver), id)), _) if receiver == target.origin => Ok(Self::Thaw(id)),
            (..) => Ok(Self::Settled),
        }
    }
}

// --- [CONTENTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Losses {
    pub finished: u64,
    pub dead_letters: u64,
    pub signals: u64,
    pub records: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{job}{}", process.as_ref().map_or_default(|process| format!(" in {process}")))]
pub struct LiveLease {
    pub job: Uuid,
    pub delivery: Uuid,
    pub group: Option<String>,
    pub version: Option<String>,
    pub process: Option<String>,
    pub release: Option<String>,
    #[schemars(with = "String")]
    pub remaining: SignedDuration,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Blocker {
    #[display("handlers at its former database still run, and no other starts there: {}", _0.iter().join(", "))]
    Leases(Vec<LiveLease>),
    #[display("standbys have yet to receive it: {}", _0.join(", "))]
    Standbys(Vec<String>),
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum MoveError {
    #[error("{queue} cannot move, as {obstacle}")]
    Refused { queue: String, obstacle: Obstacle },
    #[error("{queue} has yet to move: {blocker}")]
    Blocked { queue: String, blocker: Blocker },
    #[error(transparent)]
    Store(#[from] JobsError),
}

impl MoveError {
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::Refused { .. } => ErrorKind::InvalidInput,
            Self::Blocked { .. } => ErrorKind::HostUnreachable,
            Self::Store(failure) => failure.kind(),
        }
    }
}

// --- [DATABASES]

#[derive(Debug)]
pub struct End<'connection> {
    pub name: &'connection str,
    pub connection: &'connection mut PgConnection,
    pub schema: &'connection Schema,
}

impl End<'_> {
    async fn reach_standbys(&mut self, queue: &str, until: Instant) -> Result<(), MoveError> {
        let committed: String = ask!(self.schema, &mut *self.connection, "pg_current_wal_flush_lsn()");
        loop {
            let behind: Vec<String> = ask!(self.schema, &mut *self.connection, "jobs.standbys_behind($1::pg_lsn)", &committed);
            match behind {
                behind if behind.is_empty() => break Ok(()),
                behind if Instant::now() >= until => break Err(MoveError::Blocked { queue: queue.to_owned(), blocker: Blocker::Standbys(behind) }),
                _ => sleep(FOLLOW_INTERVAL).await,
            }
        }
    }

    async fn forget(&mut self, queue: &str, id: Option<Uuid>, destination: Option<&str>) -> Result<bool, JobsError> {
        Ok(ask!(self.schema, &mut *self.connection, "jobs.forget($1, $2, $3)", queue, id, destination))
    }

    async fn stores(&mut self, queue: &str) -> Result<bool, JobsError> { Ok(ask!(self.schema, &mut *self.connection, "EXISTS (SELECT FROM jobs.queue q WHERE q.name = $1 AND q.stored)", queue)) }

    async fn receive(&mut self, queue: &str, sending: &Schema, sender: &mut PgConnection) -> Result<(), JobsError> {
        let begun: Timestamp = ask!(sending, &mut *sender, "clock_timestamp()");
        while self.stores(queue).await? && sending.awaits_delivery(&mut *sender, queue, self.name, begun).await? {
            if sending.elect_relay(&mut *sender, self.name).await? {
                let drained = self.drain(queue, sending, sender, begun).await;
                let resigned = sending.resign_relay(&mut *sender, self.name).await;
                drained.and(resigned.map(drop))?;
            } else {
                sleep(RETRY_INTERVAL).await;
            }
        }
        Ok(())
    }

    async fn drain(&mut self, queue: &str, sending: &Schema, sender: &mut PgConnection, begun: Timestamp) -> Result<(), JobsError> {
        let (mut reply, mut was_refused) = (None, false);
        while self.stores(queue).await? && sending.awaits_delivery(&mut *sender, queue, self.name, begun).await? {
            let next = sending.exchange(&mut *sender, (self.schema, &mut *self.connection), self.name, reply.as_ref()).await?;
            let refusal = next.as_ref().and_then(|next| next.unserved(self.name, |held| held == queue));
            let is_refused = refusal.is_some();
            refusal.filter(|_| was_refused).map_or(Ok(()), Err)?;
            sleep(next.as_ref().map_or_default(Reply::pause)).await;
            (reply, was_refused) = (next.or(reply).filter(|_| !is_refused), is_refused);
        }
        Ok(())
    }
}

impl Schema {
    pub async fn preview_move(
        &self,
        executor: impl PgExecutor<'_>,
        QueueDefinition { name, location: QueueStorage { retention, stream }, .. }: &QueueDefinition<QueueStorage>,
    ) -> Result<Preview, JobsError> {
        let max_bytes = stream.and_then(|stream| stream.max_bytes).map(|bytes| i64::try_from(bytes.get()).unwrap_or(i64::MAX));
        Ok(ask!(self, executor, "json_build_object('holdings', jobs.holdings($1), 'losses', jobs.losses($1, $2, $3), 'leases', array(SELECT jobs.live_leases($1)))", name, retention.get(), max_bytes))
    }

    pub async fn follows_standbys(&self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> {
        Ok(ask!(
            self,
            executor,
            "pg_has_role('pg_read_all_stats', 'USAGE') OR pg_has_role('pg_read_all_stats', 'MEMBER WITH ADMIN OPTION') OR NOT EXISTS (
                SELECT FROM pg_catalog.pg_stat_replication r
                WHERE r.state IS NULL AND NOT EXISTS (SELECT FROM pg_catalog.pg_replication_slots s WHERE s.active_pid = r.pid AND s.slot_type = 'logical'))"
        ))
    }

    async fn awaits_delivery(&self, executor: impl PgExecutor<'_>, queue: &str, destination: &str, begun: Timestamp) -> Result<bool, JobsError> {
        Ok(ask!(
            self,
            executor,
            "EXISTS (SELECT FROM jobs.queue q JOIN jobs.outbox o ON o.queue = q.name AND o.sent_at <= $3 AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL
                     WHERE q.name = $1 AND q.destination = $2 AND q.stage = 'sending')",
            queue,
            destination,
            jiff_sqlx::Timestamp::from(begun)
        ))
    }
}

// --- [MOVES]

#[derive(Debug)]
pub struct Move<'connection> {
    pub source: End<'connection>,
    pub target: End<'connection>,
    pub definition: &'connection QueueDefinition<QueueStorage>,
}

impl<'connection> Move<'connection> {
    pub async fn review(&mut self) -> Result<Review, JobsError> {
        let (definition, [source, target]) = (self.definition, self.observe().await?);
        let home = holder(&definition.name, [(&mut self.source, &source), (&mut self.target, &target)]);
        let preview = OptionFuture::from(home.map(|End { schema, connection, .. }| schema.preview_move(&mut **connection, definition))).await.transpose()?;
        Ok(Review { next: Step::next(&definition.name, definition.location.stream.is_some(), &source, &target), preview })
    }

    pub async fn run(&mut self, within: Duration) -> Result<Arrival<'_, 'connection>, MoveError> {
        let (until, QueueDefinition { name, location, .. }, mut former) = (Instant::now() + within, self.definition, None);
        let (id, receiver) = loop {
            let [source, target] = self.observe().await?;
            let step = Step::next(name, location.stream.is_some(), &source, &target).and_then(|step| (former != Some(step)).ok_or(Obstacle::Unfinished).map(|()| step));
            let step = step.map_err(|obstacle| self.refused(obstacle))?;
            match step {
                Step::Reserve => self.reserve(&source, &target).await?,
                Step::Freeze(id) => self.freeze(id, &source, &target, until).await?,
                Step::Copy(id) => {
                    self.source.reach_standbys(name, until).await?;
                    self.copy(id).await?;
                }
                Step::Release(id) => {
                    self.target.reach_standbys(name, until).await?;
                    let IgnoredAny = ask!(self.source.schema, &mut *self.source.connection, "jobs.release_queue($1, $2)", name, id);
                }
                Step::Withdraw(id) => drop(self.target.forget(name, Some(id), Some(self.source.name)).await?),
                Step::Open(id) => break (Some(id), target.receiver(name)),
                Step::Thaw(_) | Step::Settled => break (None, target.receiver(name)),
            }
            former = Some(step);
        };
        Ok(Arrival { moving: self, id, receiver })
    }

    pub async fn give_up(&mut self) -> Result<bool, MoveError> {
        let (name, mut is_undone) = (self.definition.name.as_str(), false);
        loop {
            let [source, target] = self.observe().await?;
            is_undone |= match Step::back(name, &source, &target).map_err(|obstacle| self.refused(obstacle))? {
                Step::Withdraw(id) => self.target.forget(name, Some(id), Some(self.source.name)).await?,
                Step::Thaw(id) => self.source.forget(name, Some(id), None).await?,
                Step::Reserve | Step::Freeze(_) | Step::Copy(_) | Step::Release(_) | Step::Open(_) | Step::Settled => break Ok(is_undone),
            };
        }
    }

    fn refused(&self, obstacle: Obstacle) -> MoveError { MoveError::Refused { queue: self.definition.name.clone(), obstacle } }

    async fn observe(&mut self) -> Result<[Installation; 2], JobsError> {
        let Self { source, target, definition } = self;
        let (name, mut suspected) = (definition.name.as_str(), None);
        loop {
            let sending = source.schema.installation(source.connection, Some(name)).await?;
            let arriving = target.schema.installation(target.connection, Some(name)).await?;
            let left = left_behind(name, &sending, &arriving);
            if left.is_none() || left == suspected {
                break Ok([sending, arriving]);
            }
            suspected = left;
        }
    }

    // --- [STEPS]

    async fn reserve(&mut self, source: &Installation, target: &Installation) -> Result<(), JobsError> {
        let (QueueDefinition { name, location, .. }, End { schema, connection, .. }) = (self.definition, &mut self.target);
        let (Receiver { origin, former }, route) = (source.receiver(name), target.queues.get(name).map(|arriving| arriving.route));
        let former = former.into_iter().collect::<Vec<_>>();
        let IgnoredAny = ask!(schema, &mut **connection, "jobs.reserve_queue($1, $2, $3, $4, $5)", name, route, location.stream.is_some(), origin, former);
        Ok(())
    }

    async fn freeze(&mut self, id: Uuid, source: &Installation, target: &Installation, until: Instant) -> Result<(), MoveError> {
        let (name, End { schema, connection, .. }) = (&self.definition.name, &mut self.source);
        let route = source.queues.get(name).map(|held| held.route);
        loop {
            let leases: Vec<LiveLease> = ask!(schema, &mut **connection, "jobs.freeze_queue($1, $2, $3, $4, $5)", name, route, id, self.target.name, target.origin);
            match leases {
                leases if leases.is_empty() => break Ok(()),
                leases if Instant::now() >= until => break Err(MoveError::Blocked { queue: name.clone(), blocker: Blocker::Leases(leases) }),
                _ => sleep(RETRY_INTERVAL).await,
            }
        }
    }

    async fn copy(&mut self, id: Uuid) -> Result<(), JobsError> {
        let (definition, End { schema: sending, connection: source, .. }, End { schema: receiving, connection: target, .. }) = (self.definition, &mut self.source, &mut self.target);
        let mut reading = source.begin().await?;
        sqlx::query(UNLIMITED).execute(&mut *reading).await?;
        let departure: Option<Box<RawValue>> = ask!(sending, &mut *reading, "jobs.departure($1, $2)", &definition.name, id);
        let Some(departure) = departure else { return Ok(()) };
        let mut writing = target.begin().await?;
        sqlx::query(UNLIMITED).execute(&mut *writing).await?;
        let shift: Option<String> = ask!(receiving, &mut *writing, "jobs.prepare_arrival($1, $2, ($3::json->>'clock')::timestamptz)::text", &definition.name, id, departure.get());
        let Some(shift) = shift else { return Ok(()) };
        let departing = sqlx::query_as::<_, (String, String, String)>(sending.sql("SELECT relation, columns, query FROM jobs.departing_rows($1, $2::interval)"));
        for (relation, columns, query) in departing.bind(&definition.name).bind(shift).fetch_all(&mut *reading).await? {
            let mut arriving = writing.copy_in_raw(&format!("COPY {} ({columns}) FROM STDIN (FORMAT binary)", receiving.relation(&relation))).await?;
            let mut rows = reading.copy_out_raw(&format!("COPY ({query}) TO STDOUT (FORMAT binary)")).await?;
            while let Some(chunk) = rows.try_next().await? {
                arriving.send(chunk).await?;
            }
            arriving.finish().await?;
        }
        let IgnoredAny = ask!(receiving, &mut *writing, "jobs.complete_arrival($1, $2::jsonb)", Json(definition), departure.get());
        writing.commit().await?;
        reading.commit().await?;
        Ok(())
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
    pub async fn redirect(&mut self, schema: &Schema, sender: &mut PgConnection) -> Result<bool, JobsError> {
        let (Move { target, definition: QueueDefinition { name, .. }, .. }, Receiver { origin, former }) = (&mut *self.moving, &self.receiver);
        let former = former.iter().copied().collect::<Vec<_>>();
        let is_changed = ask!(schema, &mut *sender, "jobs.redirect($1, $2, $3, $4)", name, target.name, origin, former);
        target.receive(name, schema, sender).await?;
        Ok(is_changed)
    }

    pub async fn open(self) -> Result<Holdings, JobsError> {
        let Self { moving: Move { source: End { schema, connection, .. }, target, definition: QueueDefinition { name, .. } }, id, receiver: Receiver { origin, former } } = self;
        let IgnoredAny = ask!(
            schema,
            &mut **connection,
            "(SELECT jobs.redirect(q.name, $2, $3, $4) FROM jobs.queue q WHERE q.name = $1 AND q.stage = 'sending' AND q.peer = ANY($4))",
            name,
            target.name,
            origin,
            former.into_iter().collect::<Vec<_>>()
        );
        target.receive(name, schema, connection).await?;
        let holdings = ask!(target.schema, &mut *target.connection, "jobs.holdings($1)", name);
        target.forget(name, id, None).await?;
        Ok(holdings)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn left_behind(queue: &str, source: &Installation, target: &Installation) -> Option<Uuid> {
    let (held, arriving) = (source.queues.get(queue)?, target.queues.get(queue)?);
    let has_moved_on = !arriving.has_contents() && arriving.former.get(&source.origin) == Some(&held.route);
    (matches!(held.stage, Stage::Frozen(_)) && has_moved_on).then_some(held.route)
}

pub(super) fn holder<Place>(queue: &str, [(source, departing), (target, arriving)]: [(Place, &Installation); 2]) -> Option<Place> {
    let stage = |installation: &Installation| installation.queues.get(queue).map(|stored| stored.stage);
    match (stage(departing), stage(arriving)) {
        (Some(Stage::Serving | Stage::Closing(_)), _) => Some(source),
        (_, Some(Stage::Serving | Stage::Arrived(_))) => Some(target),
        (Some(Stage::Frozen(_)), _) => Some(source),
        (..) => None,
    }
}
