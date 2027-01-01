use core::fmt;
use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};
use tokio::sync::Notify;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::{Schema, Stage};
use zirbana_jobs::postgres::{DeadLetterEvent, OpenWork, Statistics};

use crate::errors::failure::report;
use crate::errors::refused;
use crate::operator::Context;
use crate::services::postgres::queues::{MessageExchange, is_gone, messaging};
use crate::state::Snapshot;
use crate::state::work::continuity::Database;
use crate::state::work::databases;
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[report]
#[schemars(rename = "QueueReport_of_{T}")]
#[schemars(extend("x-result" = stringify!(QueueReport)))]
pub struct QueueReport<T> {
    pub address: Address,
    pub databases: Vec<DatabaseReport<T>>,
}

impl<T> QueueReport<T> {
    fn new(address: &Address, results: impl IntoIterator<Item = (Database, T)>) -> Self {
        Self { address: address.clone(), databases: results.into_iter().map(|(database, result)| DatabaseReport { database, result }).collect() }
    }
}

impl<T: Serialize> fmt::Display for QueueReport<T> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.databases.is_empty() {
            return writeln!(out, "No sending database holds {}", self.address);
        }
        self.databases.iter().try_for_each(|DatabaseReport { database, result }| {
            writeln!(out, "{} in {database}", self.address)?;
            writeln!(out, "{}", serde_json::to_string_pretty(result).map_err(|_| fmt::Error)?)
        })
    }
}

#[report]
#[schemars(rename = "DatabaseReport_of_{T}")]
#[schemars(extend("x-result" = stringify!(DatabaseReport)))]
pub struct DatabaseReport<T> {
    pub database: Database,
    pub result: T,
}

#[report]
pub struct QueueActivity {
    pub statistics: Statistics,
    pub open_work: Vec<OpenWork>,
    pub moving: Option<OpenMove>,
}

#[report]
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

// --- [QUEUES]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct Queue {
    #[arg(help = "Queue or stream address, such as queue:orders or app:shop/stream:events")]
    pub address: Address,
    #[arg(long, value_name = "INSTANCE/NAME", help = "One of the databases that hold it, such as main/shop_db")]
    pub database: Option<Database>,
}

#[derive(Debug, Clone, Copy)]
pub enum Selection {
    Receiver,
    Sender,
    Senders,
    All,
}

struct Lookup<'run> {
    context: &'run Context<'run>,
    state: Snapshot,
    queue: &'run Queue,
    logical: Address,
    machine: Option<&'run Name>,
    publishers: Option<BTreeSet<Database>>,
}

impl<'run> Lookup<'run> {
    async fn open(context: &'run Context<'run>, queue: &'run Queue) -> Result<Self, DeploymentError> {
        let (state, (machine, subject)) = (context.state().await?, queue.address.on_machine());
        let (logical, publishers) = match subject {
            [queue @ Segment::Queue(_)] => (Address::from(queue.clone()), None),
            [owner @ Segment::App(name), resource @ (Segment::Queue(_) | Segment::Stream(_))] => {
                let requested = context.apps().find(|app| app.id.name() == name).and_then(|app| {
                    let connection = app.requested(resource)?;
                    let publisher = || state.services.database(&connection.database()?.address());
                    Some((connection.address(), connection.sends().then(|| publisher().into_iter().collect())))
                });
                requested.unwrap_or_else(|| (Address::from(owner.clone()).child(resource.clone()), None))
            }
            _ => return Err(refused(&queue.address, "use a queue name or the address of an app's queue or stream")),
        };
        Ok(Self { context, state, queue, logical, machine, publishers })
    }

    fn is_sent_from(&self, database: &Database) -> bool { self.publishers.as_ref().is_none_or(|publishers| publishers.contains(database)) }

    fn home(&self) -> Option<Database> {
        let recorded = self.state.work_of::<databases::Message>(&self.logical);
        self.state.services.database(recorded.map_or(&self.logical, |message| &message.store))
    }

    async fn answers<T>(
        &self,
        selection: Selection,
        question: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(Vec<(Database, T)>, Vec<DeploymentError>), DeploymentError> {
        let Self { context, state, queue: Queue { address, database: chosen }, machine, .. } = self;
        let is_sending = matches!(selection, Selection::Sender | Selection::Senders);
        let is_on = |database: &Database, machine: &Name| if context.environment.is_local() { context.name() == machine } else { state.writes_on(&database.instance, Some(machine)) };
        let candidates = messaging(&state.services)
            .filter(|database| chosen.as_ref().is_none_or(|chosen| chosen == database) && machine.is_none_or(|machine| is_on(database, machine)) && (!is_sending || self.is_sent_from(database)));
        let missing = || match chosen {
            Some(database) => refused(address, format!("{database} does not hold this queue or stream in the requested role")),
            None => refused(address, "no recorded database holds this queue or stream"),
        };
        if chosen.is_none() && matches!(selection, Selection::All | Selection::Senders) {
            let (results, failures) = self.read(selection, candidates, question).await;
            if results.is_empty() {
                DeploymentError::all(failures)?;
                return is_sending.then(Default::default).ok_or_else(missing);
            }
            return Ok((results, failures));
        }
        let home = self.home().filter(|_| chosen.is_none() && machine.is_none() && matches!(selection, Selection::Receiver));
        let database = match self.holder(selection, home).await? {
            Some(database) => database,
            None => self.holder(selection, candidates).await?.ok_or_else(missing)?,
        };
        let operated = self.operate(&database, selection, question).await.map_err(during(format_args!("operate on {address} in {database}")))?;
        Ok((vec![(database, operated.ok_or_else(missing)?)], Vec::new()))
    }

    async fn holder(&self, selection: Selection, candidates: impl IntoIterator<Item = Database>) -> Result<Option<Database>, DeploymentError> {
        let (found, failures) = self.read(selection, candidates, &async |_, _, _| Ok(())).await;
        DeploymentError::all(failures)?;
        let places = found.into_iter().map(|(database, ())| database).at_most_one();
        places.map_err(|places| refused(&self.queue.address, format!("choose one with `--database` from {}", places.format(", "))))
    }

    async fn read<T>(
        &self,
        selection: Selection,
        candidates: impl IntoIterator<Item = Database>,
        question: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> (Vec<(Database, T)>, Vec<DeploymentError>) {
        let reading = stream::iter(candidates).map(async |database| match self.operate(&database, selection, question).await {
            Ok(answer) => Ok(answer.map(|value| (database, value))),
            Err(error) if is_gone(&error) => Ok(None),
            Err(error) => Err(error.during(format!("read {} in {database}", self.logical))),
        });
        reading.buffered(self.context.run.parallel.get()).filter_map(async |answer| answer.transpose()).collect::<Vec<_>>().await.into_iter().partition_result()
    }

    async fn operate<T>(&self, database: &Database, selection: Selection, question: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>) -> Result<Option<T>, DeploymentError> {
        self.context
            .with_queues((&self.state).into(), database, async |connection, schema| {
                let mut transaction = connection.begin().await?;
                let Some(queue) = schema.lock_queue_at(&mut transaction, &self.logical.to_string()).await? else { return Ok(None) };
                let name = &queue.definition.name;
                let is_held = match selection {
                    Selection::Receiver => queue.is_stored(),
                    Selection::Sender | Selection::Senders => !queue.is_stored() || !schema.queue(name).conflicts(&mut *transaction, NonZero::<u16>::MIN, None).await?.is_empty(),
                    Selection::All => queue.is_stored() || self.is_sent_from(database),
                };
                if !is_held {
                    return Ok(None);
                }
                let result = question(&mut transaction, schema, name).await?;
                transaction.commit().await?;
                Ok(Some(result))
            })
            .await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn with_queue<T>(
        &self,
        queue: &Queue,
        selection: Selection,
        question: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(QueueReport<T>, Vec<DeploymentError>), DeploymentError> {
        let (results, unread) = Lookup::open(self, queue).await?.answers(selection, &question).await?;
        Ok((QueueReport::new(&queue.address, results), unread))
    }

    pub async fn queue_activity(&self, queue: &Queue) -> Result<(QueueReport<QueueActivity>, Vec<DeploymentError>), DeploymentError> {
        let observing = async |connection: &mut PgConnection, schema: &Schema, name: &str| {
            let (queue, origin) = (schema.queue(name), schema.identity(&mut *connection).await?);
            let stage = queue.find(&mut *connection).await?.map(|stored| stored.stage);
            let open_work = schema.open_work(&mut *connection).await?.into_iter().filter(|work| work.queue == name).collect();
            Ok::<_, JobsError>((origin, stage, QueueActivity { statistics: queue.statistics(connection).await?, open_work, moving: None }))
        };
        let (results, unread) = Lookup::open(self, queue).await?.answers(Selection::All, &observing).await?;
        let origins = results.iter().map(|(database, (origin, ..))| (*origin, database.clone())).collect::<BTreeMap<_, _>>();
        let activity = results.into_iter().map(|(database, (origin, stage, activity))| {
            let moving = stage.and_then(|stage| match stage {
                Stage::Sending(_) | Stage::Serving => None,
                Stage::Reserved(source) => Some(([source, origin], MoveStage::Reserved)),
                Stage::Closing(target) => Some(([origin, target], MoveStage::Closing)),
                Stage::Frozen(target) => Some(([origin, target], MoveStage::Frozen)),
                Stage::Arrived(source) => Some(([source, origin], MoveStage::Copied)),
            });
            let moving = moving.map(|(ends, stage)| {
                let [from, to] = ends.map(|end| origins.get(&end).cloned());
                OpenMove { from, to, stage }
            });
            (database, QueueActivity { moving, ..activity })
        });
        Ok((QueueReport::new(&queue.address, activity), unread))
    }

    pub async fn forget_queue(&self, queue: &Queue) -> Result<QueueReport<bool>, DeploymentError> {
        let found = Lookup::open(self, queue).await?;
        let exchange = MessageExchange::recorded(self, (&found.state).into()).await;
        let (name, abandoned) = exchange.abandoned(&found.logical, found.home(), queue.database.as_ref())?;
        let forgetting = stream::iter(abandoned).then(async |(database, route)| {
            let forgotten = self.with_queues((&found.state).into(), &database, async |connection, schema| schema.queue(&name).forget(connection, route).await).await?;
            Ok::<_, DeploymentError>((database, forgotten))
        });
        Ok(QueueReport::new(&queue.address, forgetting.try_collect::<Vec<_>>().await?))
    }

    pub(crate) async fn observe_dead(
        &self,
        state: &Snapshot,
        limit: NonZero<u16>,
        observe: impl AsyncFn(&Database, &[DeadLetterEvent]) -> Result<BTreeSet<Uuid>, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let (run, unlimited) = (self.run, self.run.unlimited());
        let context = self.with_run(&unlimited);
        let reading = stream::iter(messaging(&state.services)).map(async |database| {
            let progress = Notify::new();
            let mut scan = pin!(context.with_queues(state.into(), &database, async |connection, schema| {
                let accept = async |events: &[DeadLetterEvent]| {
                    progress.notify_one();
                    observe(&database, events).await.inspect(|_| progress.notify_one())
                };
                schema.release_dead_letters(connection, limit, accept).await
            }));
            loop {
                let current = run.renewed();
                tokio::select! {
                    result = &mut scan => break result?,
                    () = progress.notified() => (),
                    reason = current.interrupted() => break Err(current.ended(reason)),
                }
            }
        });
        let scanned = reading.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await;
        DeploymentError::collected(scanned)
    }
}
