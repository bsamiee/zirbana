use core::{ops::ControlFlow, time::Duration};
use std::collections::BTreeMap;

use futures::{TryStreamExt, future::OptionFuture};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use sqlx::{Connection, PgConnection, PgExecutor, types::Json};
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use super::queue::Queue;
use super::relay::RETRY_INTERVAL;
use super::schema::{Contents, Installation, QueueDefinition, QueueStorage, Receiver, Residence, Schema, StoredQueue};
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
    Settled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retreat {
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
        let [held, arriving] = [source, target].map(|installation| installation.queues.get(queue));
        let arrival = arriving.and_then(|arriving| arriving.former.get(&source.origin));
        let residence = arriving.map(|arriving| &arriving.residence);
        match held.map(|held| (held, &held.residence)) {
            None | Some((_, Residence::Remote { .. } | Residence::Reserved { .. })) => match residence {
                Some(Residence::Copied { id, source: from, .. }) if *from == source.origin => Ok(Self::Open(*id)),
                Some(Residence::Reserved { id, source: from, .. }) if *from == source.origin => Ok(Self::Withdraw(*id)),
                Some(Residence::Stored { .. }) if arrival.is_some() => Ok(Self::Settled),
                None | Some(Residence::Stored { .. } | Residence::Closing { .. } | Residence::Remote { .. } | Residence::Frozen { .. } | Residence::Reserved { .. } | Residence::Copied { .. }) =>
                    Err(Obstacle::NotStored),
            },
            Some((_, Residence::Frozen { id, .. })) if arrival == Some(id) => Ok(Self::Release(*id)),
            Some((_, Residence::Copied { .. })) => Err(Obstacle::Unfinished),
            Some((_, Residence::Closing { target: receiver, .. } | Residence::Frozen { target: receiver, .. })) if *receiver != target.origin => Err(Obstacle::Unfinished),
            Some((held, stage @ (Residence::Stored { .. } | Residence::Closing { .. } | Residence::Frozen { .. }))) => match (stage, residence) {
                (_, Some(Residence::Copied { source: from, .. })) if *from == source.origin => Err(Obstacle::Rewound),
                (_, Some(Residence::Closing { .. } | Residence::Frozen { .. } | Residence::Copied { .. })) => Err(Obstacle::Unfinished),
                _ if held.holds(Contents::Schedules) && source.runs_schedules && !target.runs_schedules => Err(Obstacle::SchedulesOff),
                (Residence::Frozen { id, .. }, Some(Residence::Reserved { id: reserved, .. })) if id == reserved => Ok(Self::Copy(*id)),
                (_, Some(Residence::Reserved { id, source: from, .. })) => (*from == source.origin).ok_or(Obstacle::Unfinished).map(|()| Self::Freeze(*id)),
                (_, Some(Residence::Remote { receiver, is_stream, .. }))
                    if receiver.is_none_or(|receiver| receiver == source.origin || held.former.contains_key(&receiver)) && *is_stream == held.is_stream() =>
                    Ok(Self::Reserve),
                (_, None | Some(Residence::Stored { .. } | Residence::Remote { .. })) =>
                    arriving.is_none_or(|arriving| !arriving.holds(Contents::Records)).ok_or(Obstacle::Taken).map(|()| Self::Reserve),
            },
        }
    }
}

impl Retreat {
    pub fn next(queue: &str, source: &Installation, target: &Installation) -> Result<Self, Obstacle> {
        let [held, arriving] = [source, target].map(|installation| installation.queues.get(queue));
        let arrival = arriving.and_then(|arriving| arriving.former.get(&source.origin));
        match (held.map(|held| &held.residence), arriving.map(|arriving| &arriving.residence)) {
            (_, Some(Residence::Copied { source: from, .. })) if *from == source.origin => Err(Obstacle::Arrived),
            (_, Some(Residence::Reserved { id, source: from, .. })) if *from == source.origin => Ok(Self::Withdraw(*id)),
            (Some(Residence::Frozen { id, .. }), _) if arrival == Some(id) => Err(Obstacle::Arrived),
            (Some(Residence::Frozen { target: receiver, .. }), Some(Residence::Stored { .. })) if *receiver == target.origin && arriving.is_some_and(|arriving| arriving.holds(Contents::Records)) =>
                Err(Obstacle::Taken),
            (Some(Residence::Closing { id, target: receiver, .. } | Residence::Frozen { id, target: receiver, .. }), _) if *receiver == target.origin => Ok(Self::Thaw(*id)),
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(type_name = "text", rename_all = "lowercase")]
enum Freeze {
    Refused,
    Closed,
    Frozen,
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
        let losses = sqlx::query_scalar(self.schema.sql("SELECT jobs.losses($1, $2, $3)")).bind(name).bind(retention.get()).bind(max_bytes);
        let Json(losses) = losses.fetch_one(&mut *self.connection).await?;
        Ok(Preview { holdings: self.holdings(name).await?, losses, leases: self.leases(name).await? })
    }

    async fn leases(&mut self, name: &str) -> Result<Vec<LiveLease>, JobsError> {
        let leases = sqlx::query_scalar(self.schema.sql("SELECT jobs.live_leases($1)")).bind(name).fetch_all(&mut *self.connection).await?;
        Ok(leases.into_iter().map(|Json(lease)| lease).collect())
    }

    async fn holdings(&mut self, name: &str) -> Result<Holdings, JobsError> {
        let Json(holdings) = sqlx::query_scalar(self.schema.sql("SELECT jobs.holdings($1)")).bind(name).fetch_one(&mut *self.connection).await?;
        Ok(holdings)
    }

    pub async fn follows_standbys(&mut self) -> Result<bool, JobsError> {
        let follows = "SELECT pg_has_role('pg_read_all_stats', 'USAGE') OR pg_has_role('pg_read_all_stats', 'MEMBER WITH ADMIN OPTION') OR NOT EXISTS (
                SELECT FROM pg_catalog.pg_stat_replication r
                WHERE r.state IS NULL AND NOT EXISTS (SELECT FROM pg_catalog.pg_replication_slots s WHERE s.active_pid = r.pid AND s.slot_type = 'logical'))";
        Ok(sqlx::query_scalar(follows).fetch_one(&mut *self.connection).await?)
    }

    async fn standbys_behind(&mut self, until: Instant) -> Result<Vec<String>, JobsError> {
        let committed = sqlx::query_scalar::<_, String>("SELECT pg_current_wal_flush_lsn()::text").fetch_one(&mut *self.connection).await?;
        loop {
            let behind = sqlx::query_scalar::<_, Vec<String>>(self.schema.sql("SELECT jobs.standbys_behind($1::pg_lsn)")).bind(&committed);
            match behind.fetch_one(&mut *self.connection).await? {
                behind if behind.is_empty() || Instant::now() >= until => break Ok(behind),
                _ => sleep(FOLLOW_INTERVAL).await,
            }
        }
    }

    async fn turn(&mut self, name: &str, destination: &str, Receiver { origin, former }: &Receiver) -> Result<(), JobsError> {
        let turn = "SELECT jobs.redirect(q.name, $2, $3, $4) FROM jobs.queue q WHERE q.name = $1 AND NOT q.stored AND q.moving IS NULL AND q.receiver = ANY($4)";
        let turn = sqlx::query(self.schema.sql(turn)).bind(name).bind(destination).bind(origin).bind(former.iter().copied().collect::<Vec<_>>());
        Ok(turn.execute(&mut *self.connection).await.map(drop)?)
    }

    async fn deliver(&mut self, target: &mut Home<'_>, destination: &str, name: &str) -> Result<(), JobsError> {
        let schema = self.schema;
        let begun = sqlx::query_scalar::<_, jiff_sqlx::Timestamp>("SELECT clock_timestamp()").fetch_one(&mut *self.connection).await?;
        while self.is_waiting(name, destination, begun).await? {
            if schema.elect_relay(&mut *self.connection, destination).await? {
                let drained = self.drain(target, destination, name, begun).await;
                let resigned = schema.resign_relay(&mut *self.connection, destination).await;
                drained.and(resigned)?;
            } else {
                sleep(RETRY_INTERVAL).await;
            }
        }
        Ok(())
    }

    async fn drain(&mut self, target: &mut Home<'_>, destination: &str, name: &str, begun: jiff_sqlx::Timestamp) -> Result<(), JobsError> {
        let (sending, receiving) = (self.schema, target.schema);
        let answer = sending.meet(&mut *self.connection, (receiving, &mut *target.connection), destination).await?;
        answer.serves(name, destination)?;
        while !sending.open_routes(&mut *self.connection, &answer).await? {}
        let mut answers = None::<String>;
        while let Some(batch) = sending.next_batch(&mut *self.connection, destination, &answer, answers.as_deref()).await?
            && self.is_waiting(name, destination, begun).await?
        {
            let accepted = receiving.accept(&mut *target.connection, &batch).await?;
            sleep(accepted.pause).await;
            answers = Some(accepted.answers);
        }
        Ok(())
    }

    async fn is_waiting(&mut self, name: &str, destination: &str, begun: jiff_sqlx::Timestamp) -> Result<bool, JobsError> {
        let waiting = "SELECT EXISTS (SELECT FROM jobs.queue q JOIN jobs.outbox o ON o.queue = q.name AND o.sent_at <= $3 AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL
                                      WHERE q.name = $1 AND q.destination = $2 AND q.moving IS NULL)";
        Ok(sqlx::query_scalar(self.schema.sql(waiting)).bind(name).bind(destination).bind(begun).fetch_one(&mut *self.connection).await?)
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

#[derive(Debug)]
pub enum Progress<'moving, 'connection> {
    Waiting(Blocker),
    Arrived(Arrival<'moving, 'connection>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Blocker {
    Leases(Vec<LiveLease>),
    Standbys(Vec<String>),
}

impl Move<'_> {
    pub async fn review(&mut self) -> Result<Review, JobsError> {
        let (source, target) = self.observe().await?;
        let name = &self.definition.name;
        let holder = match (source.queues.get(name).map(|held| &held.residence), target.queues.get(name).map(|held| &held.residence)) {
            (Some(Residence::Stored { .. } | Residence::Closing { .. } | Residence::Frozen { .. }), _) => Some(&mut self.source),
            (_, Some(Residence::Stored { .. } | Residence::Copied { .. })) => Some(&mut self.target),
            (..) => None,
        };
        let preview = OptionFuture::from(holder.map(|holder| holder.preview(self.definition))).await.transpose()?;
        Ok(Review { next: self.next(&source, &target), preview })
    }

    pub async fn give_up(&mut self) -> Result<bool, JobsError> {
        let mut is_undone = false;
        loop {
            let (source, target) = self.observe().await?;
            let name = &self.definition.name;
            let undo = match Retreat::next(name, &source, &target).map_err(|obstacle| self.refused(obstacle))? {
                Retreat::Withdraw(id) => self.withdraw(id).await?,
                Retreat::Thaw(id) => sqlx::query_scalar::<_, bool>(self.source.schema.sql("SELECT jobs.thaw_queue($1, $2)")).bind(name).bind(id).fetch_one(&mut *self.source.connection).await?,
                Retreat::Settled => break Ok(is_undone),
            };
            is_undone |= undo;
        }
    }

    async fn withdraw(&mut self, id: Uuid) -> Result<bool, JobsError> {
        let withdraw = sqlx::query_scalar(self.target.schema.sql("SELECT jobs.withdraw_reservation($1, $2, $3)")).bind(&self.definition.name).bind(id).bind(self.former);
        Ok(withdraw.fetch_one(&mut *self.target.connection).await?)
    }

    fn refused(&self, obstacle: Obstacle) -> JobsError { JobsError::MoveRefused { queue: self.definition.name.clone(), obstacle } }

    fn next(&self, source: &Installation, target: &Installation) -> Result<Step, Obstacle> {
        let QueueDefinition { name, location, .. } = self.definition;
        match source.queues.get(name) {
            Some(StoredQueue { residence: Residence::Stored { storage } | Residence::Closing { storage, .. }, .. }) if storage.stream.is_some() != location.stream.is_some() =>
                Err(Obstacle::OtherKind),
            Some(StoredQueue { residence: Residence::Frozen { is_stream, .. }, .. }) if *is_stream != location.stream.is_some() => Err(Obstacle::OtherKind),
            _ => Step::next(name, source, target),
        }
    }

    async fn observe(&mut self) -> Result<(Installation, Installation), JobsError> {
        let (Home { connection: source, schema: sending }, Home { connection: target, schema: receiving }) = (&mut self.source, &mut self.target);
        let name = Some(self.definition.name.as_str());
        let (source, target) = tokio::join!(sending.installation(source, name), receiving.installation(target, name));
        Ok((source?, target?))
    }
}

// --- [STEPS]

impl<'connection> Move<'connection> {
    pub async fn run(&mut self, within: Duration) -> Result<Progress<'_, 'connection>, JobsError> {
        let until = Instant::now() + within;
        let mut repeated = None;
        let (id, receiver) = loop {
            let (source, target) = self.observe().await?;
            let step = self.next(&source, &target).and_then(|step| (repeated != Some(step)).ok_or(Obstacle::Unfinished).map(|()| step)).map_err(|obstacle| self.refused(obstacle))?;
            let taken = match step {
                Step::Reserve => ControlFlow::Continue(self.reserve(&source.receiver(&self.definition.name)).await?),
                Step::Freeze(id) => {
                    self.target.schema.retire_partitions(&mut *self.target.connection).await?;
                    self.freeze(id, target.origin, until).await?
                }
                Step::Copy(id) => match self.source.standbys_behind(until).await? {
                    behind if behind.is_empty() => ControlFlow::Continue(self.copy(id).await?),
                    behind => ControlFlow::Break(Blocker::Standbys(behind)),
                },
                Step::Release(id) => match self.target.standbys_behind(until).await? {
                    behind if behind.is_empty() => ControlFlow::Continue(self.release(id).await?),
                    behind => ControlFlow::Break(Blocker::Standbys(behind)),
                },
                Step::Withdraw(id) => ControlFlow::Continue(self.withdraw(id).await?),
                Step::Open(id) => break (Some(id), target.receiver(&self.definition.name)),
                Step::Settled => break (None, target.receiver(&self.definition.name)),
            };
            match taken {
                ControlFlow::Continue(is_taken) => repeated = (!is_taken).then_some(step),
                ControlFlow::Break(blocker) => return Ok(Progress::Waiting(blocker)),
            }
        };
        Ok(Progress::Arrived(Arrival { moving: self, id, receiver }))
    }

    async fn reserve(&mut self, Receiver { origin, former }: &Receiver) -> Result<bool, JobsError> {
        let QueueDefinition { name, location, .. } = self.definition;
        let reserve = sqlx::query_scalar(self.target.schema.sql("SELECT jobs.reserve_queue($1, $2, $3, $4)")).bind(name).bind(location.stream.is_some()).bind(origin);
        Ok(reserve.bind(former.iter().copied().collect::<Vec<_>>()).fetch_one(&mut *self.target.connection).await?)
    }

    async fn freeze(&mut self, id: Uuid, receiver: Uuid, until: Instant) -> Result<ControlFlow<Blocker, bool>, JobsError> {
        let (name, schema) = (&self.definition.name, self.source.schema);
        loop {
            let freeze = sqlx::query_scalar(schema.sql("SELECT jobs.freeze_queue($1, $2, $3, $4)")).bind(name).bind(id).bind(self.destination).bind(receiver);
            match freeze.fetch_one(&mut *self.source.connection).await? {
                Freeze::Refused => break Ok(ControlFlow::Continue(false)),
                Freeze::Frozen => break Ok(ControlFlow::Continue(true)),
                Freeze::Closed => match self.source.leases(name).await? {
                    leases if !leases.is_empty() && Instant::now() >= until => break Ok(ControlFlow::Break(Blocker::Leases(leases))),
                    leases if leases.is_empty() => {}
                    _ => sleep(RETRY_INTERVAL).await,
                },
            }
        }
    }

    async fn copy(&mut self, id: Uuid) -> Result<bool, JobsError> {
        let (source, target, definition) = (self.source.schema, self.target.schema, self.definition);
        let mut reading = self.source.connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY").await?;
        sqlx::query(UNLIMITED).execute(&mut *reading).await?;
        let departure = sqlx::query_scalar::<_, Option<Box<RawValue>>>(source.sql("SELECT jobs.departure($1, $2)")).bind(&definition.name).bind(id).fetch_one(&mut *reading).await?;
        let Some(departure) = departure else { return Ok(false) };
        let mut writing = self.target.connection.begin().await?;
        sqlx::query(UNLIMITED).execute(&mut *writing).await?;
        let prepared = sqlx::query_as::<_, (String, Option<i64>, Option<String>)>(target.sql("SELECT shift::text, first_position, relation FROM jobs.prepare_arrival($1, $2, $3::json)"));
        let prepared = prepared.bind(Json(definition)).bind(id).bind(departure.get()).fetch_all(&mut *writing).await?;
        let Some((shift, ..)) = prepared.first() else { return Ok(false) };
        let partitions = prepared.iter().filter_map(|(_, first, relation)| first.zip(relation.as_deref())).collect::<BTreeMap<_, _>>();
        let departing = sqlx::query_as::<_, (String, Option<i64>, String, String)>(source.sql("SELECT relation, first_position, columns, query FROM jobs.departing_rows($1, $2::interval)"));
        for (relation, first, columns, query) in departing.bind(&definition.name).bind(shift).fetch_all(&mut *reading).await? {
            let relation = first.and_then(|first| partitions.get(&first).copied()).unwrap_or(&relation);
            let mut arriving = writing.copy_in_raw(&format!("COPY {} ({columns}) FROM STDIN (FORMAT binary)", target.relation(relation))).await?;
            let mut rows = reading.copy_out_raw(&format!("COPY ({query}) TO STDOUT (FORMAT binary)")).await?;
            while let Some(chunk) = rows.try_next().await? {
                arriving.send(chunk).await?;
            }
            arriving.finish().await?;
        }
        sqlx::query(target.sql("SELECT jobs.complete_arrival($1, $2::json)")).bind(Json(definition)).bind(departure.get()).execute(&mut *writing).await?;
        writing.commit().await?;
        reading.commit().await?;
        Ok(true)
    }

    async fn release(&mut self, id: Uuid) -> Result<bool, JobsError> {
        let release = sqlx::query_scalar(self.source.schema.sql("SELECT jobs.release_queue($1, $2)")).bind(&self.definition.name).bind(id);
        Ok(release.fetch_one(&mut *self.source.connection).await?)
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
        let redirect = sqlx::query_scalar(sender.schema.sql("SELECT jobs.redirect($1, $2, $3, $4)")).bind(name).bind(*destination).bind(origin);
        let is_changed = redirect.bind(former.iter().copied().collect::<Vec<_>>()).fetch_one(&mut *sender.connection).await?;
        sender.deliver(target, destination, name).await?;
        Ok(is_changed)
    }

    pub async fn open(self) -> Result<Holdings, JobsError> {
        let Move { source, target, destination, definition: QueueDefinition { name, .. }, .. } = self.moving;
        source.turn(name, destination, &self.receiver).await?;
        source.deliver(target, destination, name).await?;
        let holdings = target.holdings(name).await?;
        let finish = self.id.map(|id| sqlx::query(target.schema.sql("SELECT jobs.finish_move($1, $2)")).bind(name).bind(id).execute(&mut *target.connection));
        OptionFuture::from(finish).await.transpose()?;
        Ok(holdings)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<M, Kind> Queue<'_, M, Kind> {
    pub async fn forget_move(self, executor: impl PgExecutor<'_>) -> Result<bool, JobsError> {
        Ok(sqlx::query_scalar(self.schema.sql("SELECT jobs.forget_move($1)")).bind(self.name).fetch_one(executor).await?)
    }
}
