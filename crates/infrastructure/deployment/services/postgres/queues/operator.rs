use core::pin::pin;
use core::{iter, num::NonZero};
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use sqlx::{Connection, PgConnection};
use tokio::sync::Notify;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::resource::queue::Role;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::DeadLetterEvent;
use zirbana_jobs::postgres::schema::{Schema, StoredQueue};
use zirbana_placement::services::Instance;

use super::session;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::postgres::queues::exchange::{Abandonment, MessageExchange, is_gone, located, messaging};
use crate::services::{Administration, RecordSource};
use crate::state::Snapshot;
use crate::state::work::continuity::Database;
use crate::state::work::{Resource, databases};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Selection {
    Receiver,
    Sender,
    Senders,
    All,
}

enum Publisher {
    Any,
    App(Option<Database>),
}

struct Message<'address> {
    logical: Address,
    machine: Option<&'address Name>,
    receiver: Option<Database>,
    publisher: Publisher,
}

impl Message<'_> {
    fn accepts(&self, database: &Database, selection: Selection) -> bool {
        match selection {
            Selection::Receiver => self.receiver.as_ref().is_none_or(|home| home == database),
            Selection::Sender | Selection::Senders => match &self.publisher {
                Publisher::Any => true,
                Publisher::App(home) => home.as_ref() == Some(database),
            },
            Selection::All => true,
        }
    }

    fn holds(&self, database: &Database, selection: Selection, queue: &StoredQueue) -> bool {
        let is_placed = match (queue.is_stored(), selection) {
            (true, Selection::Receiver | Selection::All) => true,
            (true, Selection::Sender | Selection::Senders) | (false, Selection::Receiver) => false,
            (false, Selection::Sender | Selection::Senders | Selection::All) => self.accepts(database, Selection::Sender),
        };
        is_placed && queue.is_stream() == (self.logical.kind() == Kind::Stream)
    }
}

pub(crate) struct Queues<'state, 'project> {
    pub(crate) operator: &'state Operator<'project>,
    pub(crate) state: &'state Snapshot,
}

impl Queues<'_, '_> {
    fn databases(&self) -> impl Iterator<Item = Database> { messaging(&self.state.services) }

    async fn database<T>(&self, run: &Run, Database { instance, name }: &Database, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
        let schema = Schema::default();
        let asking = async |server: Administration<'_>| session(&server, name, None, async |connection| work(connection, &schema).await).await;
        self.operator.administer(run, RecordSource::Store, instance, asking).await
    }

    fn on_machine(&self, database: &Database, machine: &Name) -> bool {
        self.operator.environment.map_or_else(|| self.operator.name() == *machine, |_| self.state.writer(&database.instance).is_ok_and(|server| server.machine.map(Id::name) == Some(machine)))
    }

    // --- [SELECTION]

    fn message<'address>(&self, address: &'address Address, selected: Option<&Database>, selection: Selection) -> Result<Message<'address>, DeploymentError> {
        let (machine, subject) = address.on_machine();
        let (logical, publisher) = match subject {
            [queue @ Segment::Queue(_)] => (Address::from(queue.clone()), Publisher::Any),
            [owner @ Segment::App(name), resource @ (Segment::Queue(_) | Segment::Stream(_))] => {
                let app = self.operator.document.app(name).filter(|app| self.operator.environment.is_none_or(|environment| environment.runs(&app.id)));
                let requested = app.and_then(|app| {
                    let (key, request) = match resource {
                        Segment::Queue(key) => app.resources.get_key_value(key.as_ref()),
                        Segment::Stream(key) => app.resources.get_key_value(key),
                        _ => None,
                    }?;
                    let logical = request.address(&app.id, key);
                    let publisher = match request.queue_role() {
                        Some(Role::Sender) => Publisher::App(app.publishing_database(key).and_then(|key| app.address(key)).and_then(|database| located(&self.state.services, &database))),
                        Some(Role::Receiver | Role::Private) | None => Publisher::Any,
                    };
                    (logical.kind() == Kind::from(resource)).then_some((logical, publisher))
                });
                requested.unwrap_or_else(|| (Address::from(owner.clone()).child(resource.clone()), Publisher::Any))
            }
            _ => return Err(refused(address, "use a queue name or the address of an app's queue or stream")),
        };
        let receiver = match (selection, selected, machine) {
            (Selection::Receiver, None, None) => {
                let recorded = self.state.work(&logical).and_then(databases::Message::work);
                located(&self.state.services, recorded.map_or(&logical, |message| &message.store))
            }
            _ => None,
        };
        Ok(Message { logical, machine, receiver, publisher })
    }

    // --- [REQUESTS]

    async fn operate<T>(
        &self,
        run: &Run,
        database: &Database,
        message: &Message<'_>,
        selection: Selection,
        work: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<Option<T>, DeploymentError> {
        self.database(run, database, async |connection, schema| {
            let mut transaction = connection.begin().await?;
            let Some(queue) = schema.lock_queue_at(&mut transaction, &message.logical.to_string()).await? else { return Ok(None) };
            let was_sender = queue.is_stored() && matches!(selection, Selection::Sender | Selection::Senders) && message.accepts(database, Selection::Sender);
            let is_set_aside = was_sender && !schema.queue(&queue.name).conflicts(&mut *transaction, NonZero::<u16>::MIN, None).await?.is_empty();
            if !is_set_aside && !message.holds(database, selection, &queue) {
                return Ok(None);
            }
            let result = work(&mut transaction, schema, &queue.name).await?;
            transaction.commit().await?;
            Ok(Some(result))
        })
        .await
    }

    async fn read<T>(
        &self,
        run: &Run,
        message: &Message<'_>,
        candidates: impl Iterator<Item = Database>,
        selection: Selection,
        read: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> (Vec<(Database, T)>, Vec<DeploymentError>) {
        let reading = stream::iter(candidates).map(async |database| match self.operate(run, &database, message, selection, &read).await {
            Ok(answer) => Ok(answer.map(|value| (database, value))),
            Err(error) if is_gone(&error) => Ok(None),
            Err(error) => Err(error.during(format!("read {} in {database}", message.logical))),
        });
        reading.buffered(run.parallel.get()).filter_map(async |answer| answer.transpose()).collect::<Vec<_>>().await.into_iter().partition_result()
    }

    pub(crate) async fn apply<T>(
        &self,
        run: &Run,
        address: &Address,
        selected: Option<&Database>,
        selection: Selection,
        work: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(Vec<(Database, T)>, Vec<DeploymentError>), DeploymentError> {
        let message = self.message(address, selected, selection)?;
        let candidates = self.databases().filter(|database| {
            selected.is_none_or(|selected| selected == database) && message.machine.is_none_or(|machine| self.on_machine(database, machine)) && message.accepts(database, selection)
        });
        let missing = || match selected {
            Some(database) => refused(address, format!("{database} does not hold this queue or stream in the requested role")),
            None => refused(address, "no recorded database holds this queue or stream"),
        };
        let single = match (selection, selected) {
            (Selection::All | Selection::Senders, None) => {
                let (found, failures) = self.read(run, &message, candidates, selection, work).await;
                return match found.as_slice() {
                    [] => {
                        DeploymentError::all(failures)?;
                        matches!(selection, Selection::Senders).then_some((found, Vec::new())).ok_or_else(missing)
                    }
                    _ => Ok((found, failures)),
                };
            }
            _ => candidates.at_most_one(),
        };
        let database = match single {
            Ok(only) => only,
            Err(several) => self.holder(run, address, &message, several, selection).await?,
        }
        .ok_or_else(missing)?;
        let operate = async |database: Database, message: &Message<'_>| {
            let worked = self.operate(run, &database, message, selection, &work).await.map_err(|error| error.during(format!("operate on {address} in {database}")))?;
            Ok::<_, DeploymentError>(worked.map(|result| (database, result)))
        };
        let message = match operate(database, &message).await? {
            Some(worked) => return Ok((vec![worked], Vec::new())),
            None if message.receiver.is_none() => return Err(missing()),
            None => Message { receiver: None, ..message },
        };
        let elsewhere = self.holder(run, address, &message, self.databases(), selection).await?.ok_or_else(missing)?;
        let worked = operate(elsewhere, &message).await?.ok_or_else(missing)?;
        Ok((vec![worked], Vec::new()))
    }

    async fn holder(&self, run: &Run, address: &Address, message: &Message<'_>, candidates: impl Iterator<Item = Database>, selection: Selection) -> Result<Option<Database>, DeploymentError> {
        let (found, failures) = self.read(run, message, candidates, selection, async |_, _, _| Ok(())).await;
        DeploymentError::all(failures)?;
        let places = found.into_iter().map(|(database, ())| database).at_most_one();
        places.map_err(|places| refused(address, format!("choose a database with --instance and --database from {}", places.format(", "))))
    }

    pub(crate) async fn forget(&self, run: &Run, address: &Address, gone: Option<&Database>) -> Result<Vec<(Database, bool)>, DeploymentError> {
        let Message { logical, .. } = self.message(address, gone, Selection::All)?;
        let recorded = self.state.work(&logical).and_then(databases::Message::work);
        let home = located(&self.state.services, recorded.map_or(&logical, |message| &message.store));
        let exchange = MessageExchange::read(self.operator, run, iter::empty::<&Instance<()>>(), (self.state, RecordSource::Store), |_| true).await;
        let (queue, abandoned) = exchange.abandoned(&logical, home, gone)?;
        let forgetting = stream::iter(abandoned).then(async |(database, abandonment)| {
            let forgetting = self.database(run, &database, async |connection, schema| match abandonment {
                Abandonment::Destination => schema.queue(&queue).forget_destination(connection).await.map(|()| true),
                Abandonment::Move => schema.queue(&queue).forget_move(connection).await,
            });
            let forgotten = forgetting.await?;
            Ok::<_, DeploymentError>((database, forgotten))
        });
        forgetting.try_collect().await
    }

    // --- [DEAD_LETTERS]

    pub(crate) async fn observe_dead(
        &self,
        run: &Run,
        limit: NonZero<u16>,
        observe: impl AsyncFn(&Database, &[DeadLetterEvent]) -> Result<BTreeSet<Uuid>, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let unlimited = &run.unlimited();
        let reading = stream::iter(self.databases()).map(async |database| {
            let progress = Notify::new();
            let mut scan = pin!(self.database(unlimited, &database, async |connection, schema| {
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
