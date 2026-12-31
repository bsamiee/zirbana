use core::pin::pin;
use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};
use tokio::sync::Notify;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Segment};
use zirbana::resource::queue::Role;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::{self, Schema};
use zirbana_jobs::postgres::{DeadLetterEvent, OpenWork, Statistics};
use zirbana_placement::services::Instance;

use super::session;
use crate::DeploymentError;
use crate::errors::refused;
use crate::operator::Context;
use crate::services::Administration;
use crate::services::postgres::queues::exchange::{MessageExchange, is_gone, located, messaging};
use crate::state::Snapshot;
use crate::state::work::continuity::Database;
use crate::state::work::databases;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Selection {
    Receiver,
    Sender,
    Senders,
    All,
}

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "QueueReport_of_{T}")]
#[schemars(extend("x-result" = stringify!(QueueReport)))]
pub struct QueueReport<T> {
    pub address: Address,
    pub databases: Vec<DatabaseReport<T>>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DatabaseReport_of_{T}")]
#[schemars(extend("x-result" = stringify!(DatabaseReport)))]
pub struct DatabaseReport<T> {
    pub database: Database,
    pub result: T,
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

// --- [MESSAGES]

enum Publisher {
    Any,
    App(Option<Database>),
}

struct Message<'address> {
    address: &'address Address,
    logical: Address,
    machine: Option<&'address Name>,
    publisher: Publisher,
    selection: Selection,
}

impl Message<'_> {
    fn is_sent_from(&self, database: &Database) -> bool { if let Publisher::App(home) = &self.publisher { home.as_ref() == Some(database) } else { true } }
}

// --- [QUEUES]

pub(crate) struct Queues<'state> {
    pub(crate) context: &'state Context<'state>,
    pub(crate) state: &'state Snapshot,
}

impl Queues<'_> {
    fn databases(&self) -> impl Iterator<Item = Database> { messaging(&self.state.services) }

    async fn database<T>(&self, Database { instance, name }: &Database, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
        let schema = Schema::default();
        let asking = async |server: Administration<'_>| session(&server, name, async |connection| work(connection, &schema).await).await;
        self.context.administer(self.state.into(), instance, asking).await
    }

    fn home(&self, message: &Address) -> Option<Database> {
        let recorded = self.state.work_of::<databases::Message>(message);
        located(&self.state.services, recorded.map_or(message, |message| &message.store))
    }

    fn on_machine(&self, database: &Database, machine: &Name) -> bool {
        self.context.environment.map_or_else(|| self.context.name() == *machine, |_| self.state.writer(&database.instance).is_ok_and(|server| server.machine.map(Id::name) == Some(machine)))
    }

    // --- [SELECTION]

    fn message<'address>(&self, address: &'address Address, selection: Selection) -> Result<Message<'address>, DeploymentError> {
        let (machine, subject) = address.on_machine();
        let (logical, publisher) = match subject {
            [queue @ Segment::Queue(_)] => (Address::from(queue.clone()), Publisher::Any),
            [owner @ Segment::App(name), resource @ (Segment::Queue(_) | Segment::Stream(_))] => {
                let requested = self.context.apps().find(|app| app.id.name() == name).and_then(|app| {
                    let (key, request) = app.resources.iter().find(|(key, request)| request.segment(key).as_ref() == Some(resource))?;
                    let publisher = match request.queue_role() {
                        Some(Role::Sender) => Publisher::App(app.publishing_database(key).and_then(|key| app.address(key)).and_then(|database| located(&self.state.services, &database))),
                        Some(Role::Receiver | Role::Private) | None => Publisher::Any,
                    };
                    Some((request.address(&app.id, key), publisher))
                });
                requested.unwrap_or_else(|| (Address::from(owner.clone()).child(resource.clone()), Publisher::Any))
            }
            _ => return Err(refused(address, "use a queue name or the address of an app's queue or stream")),
        };
        Ok(Message { address, logical, machine, publisher, selection })
    }

    // --- [REQUESTS]

    async fn operate<T>(&self, database: &Database, message: &Message<'_>, work: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>) -> Result<Option<T>, DeploymentError> {
        self.database(database, async |connection, schema| {
            let mut transaction = connection.begin().await?;
            let Some(queue) = schema.lock_queue_at(&mut transaction, &message.logical.to_string()).await? else { return Ok(None) };
            let name = &queue.definition.name;
            let is_held = match message.selection {
                Selection::Receiver => queue.is_stored(),
                Selection::Sender | Selection::Senders => !queue.is_stored() || !schema.queue(name).conflicts(&mut *transaction, NonZero::<u16>::MIN, None).await?.is_empty(),
                Selection::All => queue.is_stored() || message.is_sent_from(database),
            };
            if !is_held {
                return Ok(None);
            }
            let result = work(&mut transaction, schema, name).await?;
            transaction.commit().await?;
            Ok(Some(result))
        })
        .await
    }

    async fn read<T>(
        &self,
        message: &Message<'_>,
        candidates: impl IntoIterator<Item = Database>,
        read: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> (Vec<(Database, T)>, Vec<DeploymentError>) {
        let reading = stream::iter(candidates).map(async |database| match self.operate(&database, message, read).await {
            Ok(answer) => Ok(answer.map(|value| (database, value))),
            Err(error) if is_gone(&error) => Ok(None),
            Err(error) => Err(error.during(format!("read {} in {database}", message.logical))),
        });
        reading.buffered(self.context.run.parallel.get()).filter_map(async |answer| answer.transpose()).collect::<Vec<_>>().await.into_iter().partition_result()
    }

    async fn holder(&self, message: &Message<'_>, candidates: impl IntoIterator<Item = Database>) -> Result<Option<Database>, DeploymentError> {
        let (found, failures) = self.read(message, candidates, &async |_, _, _| Ok(())).await;
        DeploymentError::all(failures)?;
        let places = found.into_iter().map(|(database, ())| database).at_most_one();
        places.map_err(|places| refused(message.address, format!("choose one with `--database` from {}", places.format(", "))))
    }

    async fn apply<T>(
        &self,
        message: &Message<'_>,
        selected: Option<&Database>,
        work: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(Vec<(Database, T)>, Vec<DeploymentError>), DeploymentError> {
        let &Message { address, machine, selection, .. } = message;
        let is_sending = matches!(selection, Selection::Sender | Selection::Senders);
        let candidates = self.databases().filter(|database| {
            selected.is_none_or(|selected| selected == database) && machine.is_none_or(|machine| self.on_machine(database, machine)) && (!is_sending || message.is_sent_from(database))
        });
        let missing = || match selected {
            Some(database) => refused(address, format!("{database} does not hold this queue or stream in the requested role")),
            None => refused(address, "no recorded database holds this queue or stream"),
        };
        if selected.is_none() && matches!(selection, Selection::All | Selection::Senders) {
            let (results, failures) = self.read(message, candidates, work).await;
            if results.is_empty() {
                DeploymentError::all(failures)?;
                return is_sending.then(Default::default).ok_or_else(missing);
            }
            return Ok((results, failures));
        }
        let is_unplaced = selected.is_none() && machine.is_none() && matches!(selection, Selection::Receiver);
        let home = is_unplaced.then(|| self.home(&message.logical)).flatten();
        let database = match self.holder(message, home).await? {
            Some(database) => database,
            None => self.holder(message, candidates).await?.ok_or_else(missing)?,
        };
        let operated = self.operate(&database, message, work).await.map_err(|error| error.during(format!("operate on {address} in {database}")))?;
        Ok((vec![(database, operated.ok_or_else(missing)?)], Vec::new()))
    }

    // --- [DEAD_LETTERS]

    pub(crate) async fn observe_dead(&self, limit: NonZero<u16>, observe: impl AsyncFn(&Database, &[DeadLetterEvent]) -> Result<BTreeSet<Uuid>, DeploymentError>) -> Result<(), DeploymentError> {
        let (run, unlimited) = (self.context.run, self.context.run.unlimited());
        let queues = Queues { context: &self.context.with_run(&unlimited), state: self.state };
        let reading = stream::iter(self.databases()).map(async |database| {
            let progress = Notify::new();
            let mut scan = pin!(queues.database(&database, async |connection, schema| {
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
        DeploymentError::all(scanned.into_iter().filter_map(Result::err))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn with_queue<T>(
        &self,
        address: &Address,
        database: Option<&Database>,
        selection: Selection,
        work: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(QueueReport<T>, Vec<DeploymentError>), DeploymentError> {
        let queues = Queues { context: self, state: &self.state().await? };
        let (results, unread) = queues.apply(&queues.message(address, selection)?, database, &work).await?;
        Ok((QueueReport::new(address, results), unread))
    }

    pub async fn queue_activity(&self, address: &Address, database: Option<&Database>) -> Result<(QueueReport<QueueActivity>, Vec<DeploymentError>), DeploymentError> {
        let observing = async |connection: &mut PgConnection, schema: &Schema, name: &str| {
            let (queue, origin) = (schema.queue(name), schema.identity(&mut *connection).await?);
            let moving = queue.find(&mut *connection).await?.and_then(|stored| Some((stored.moving?, stored.is_stored())));
            let open_work = schema.open_work(&mut *connection).await?.into_iter().filter(|work| work.queue == name).collect();
            Ok::<_, JobsError>((origin, moving, QueueActivity { statistics: queue.statistics(connection).await?, open_work, moving: None }))
        };
        let queues = Queues { context: self, state: &self.state().await? };
        let (results, unread) = queues.apply(&queues.message(address, Selection::All)?, database, &observing).await?;
        let origins = results.iter().map(|(database, (origin, ..))| (*origin, database.clone())).collect::<BTreeMap<_, _>>();
        let activity = results.into_iter().map(|(database, (origin, moving, activity))| {
            let moving = moving.map(|(moving, is_stored)| {
                let ([from, to], stage) = match moving {
                    schema::OpenMove::Departing { target, .. } => ([origin, target], if is_stored { MoveStage::Closing } else { MoveStage::Frozen }),
                    schema::OpenMove::Arriving { source, .. } => ([source, origin], if is_stored { MoveStage::Copied } else { MoveStage::Reserved }),
                };
                OpenMove { from: origins.get(&from).cloned(), to: origins.get(&to).cloned(), stage }
            });
            (database, QueueActivity { moving, ..activity })
        });
        Ok((QueueReport::new(address, activity), unread))
    }

    pub async fn forget_queue(&self, address: &Address, gone: Option<&Database>) -> Result<QueueReport<bool>, DeploymentError> {
        let queues = Queues { context: self, state: &self.state().await? };
        let Message { logical, .. } = queues.message(address, Selection::Senders)?;
        let exchange = MessageExchange::read(self, iter::empty::<&Instance<()>>(), queues.state.into(), |_| true).await;
        let (queue, abandoned) = exchange.abandoned(&logical, queues.home(&logical), gone)?;
        let forgetting = stream::iter(abandoned).then(async |(database, route)| {
            let forgotten = queues.database(&database, async |connection, schema| schema.queue(&queue).forget(connection, route).await).await?;
            Ok::<_, DeploymentError>((database, forgotten))
        });
        Ok(QueueReport::new(address, forgetting.try_collect::<Vec<_>>().await?))
    }
}
