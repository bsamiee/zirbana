use core::num::NonZero;
use core::pin::pin;
use std::collections::BTreeSet;

use futures::{StreamExt, stream};
use itertools::Itertools;
use sqlx::{Connection, PgConnection};
use tokio::sync::Notify;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::resource::queue::Role;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::DeadLetterEvent;
use zirbana_jobs::postgres::schema::{QueueLocation, Schema, StoredQueue};

use super::session;
use crate::DeploymentError;
use crate::continuity::Database;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::ServiceTarget;
use crate::state::Snapshot;
use crate::worker::{historical, is_gone};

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
        let stream = self.logical.kind() == Kind::Stream;
        match queue.definition.location {
            QueueLocation::Remote { is_stream, .. } => stream == is_stream && !matches!(selection, Selection::Receiver) && self.accepts(database, Selection::Sender),
            QueueLocation::Local { stream: storage, .. } => stream == storage.is_some() && matches!(selection, Selection::Receiver | Selection::All),
        }
    }
}

pub(crate) struct Queues<'state, 'project> {
    pub(crate) operator: &'state Operator<'project>,
    pub(crate) state: &'state Snapshot,
}

impl Queues<'_, '_> {
    fn databases(&self) -> impl Iterator<Item = Database> {
        let services = &self.state.services;
        historical(services.instances.keys(), services).map(|(stored, name)| Database { instance: stored.name.clone(), name })
    }

    async fn database<T>(&self, run: &Run, database: &Database, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
        let schema = Schema::default();
        let machine = self.operator.machine_of(&database.instance, self.state)?;
        let docker = self.operator.docker(machine, self.state).await?;
        let service = ServiceTarget { docker: &docker, project: &self.operator.project, stored: self.state.services.stored(&database.instance)?, bound: run.parallel };
        session(&service.postgres()?, &database.name, None, async |connection| work(connection, &schema).await).await
    }

    fn on_machine(&self, database: &Database, machine: &Name) -> bool {
        self.operator.environment.map_or_else(|| self.operator.name() == *machine, |_| self.state.home(&database.instance) == Some(machine))
    }

    // --- [SELECTION]

    fn home(&self, owner: &Address) -> Option<Database> {
        let (instance, name) = self.state.services.home(owner)?;
        Some(Database { instance: instance.clone(), name: name.to_owned() })
    }

    fn message<'address>(&self, address: &'address Address, selected: Option<&Database>, selection: Selection) -> Result<Message<'address>, DeploymentError> {
        let (machine, subject) = match address.segments() {
            [Segment::Machine(machine), subject @ ..] => (Some(machine), subject),
            subject => (None, subject),
        };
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
                        Some(Role::Sender) => Publisher::App(app.publishing_database(key).and_then(|key| app.address(key)).and_then(|database| self.home(&database))),
                        Some(Role::Receiver | Role::Private) | None => Publisher::Any,
                    };
                    (logical.kind() == Kind::from(resource)).then_some((logical, publisher))
                });
                requested.unwrap_or_else(|| (Address::from(owner.clone()).child(resource.clone()), Publisher::Any))
            }
            _ => return Err(unavailable(address, "use a queue name or the address of an app's queue or stream")),
        };
        let receiver = match (selection, selected, machine) {
            (Selection::Receiver, None, None) => {
                let owning = self.state.record(&logical).and_then(|record| record.standing.as_ref()?.work.get("in")).map(serde_path_to_error::deserialize).transpose()?;
                self.home(owning.as_ref().unwrap_or(&logical))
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
            let queue = schema.lock_queue_at(&mut transaction, &message.logical.to_string()).await?;
            let Some(queue) = queue.filter(|queue| message.holds(database, selection, queue)) else { return Ok(None) };
            let result = work(&mut transaction, schema, &queue.definition.name).await?;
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
        let reading = stream::iter(candidates).map(async |database| match run.bounded(async || self.operate(run, &database, message, selection, &read).await).await {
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
            Some(database) => unavailable(address, format!("{database} does not hold this queue or stream in the requested role")),
            None => unavailable(address, "no recorded database holds this queue or stream"),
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
            Err(several) => {
                let (found, failures) = self.read(run, &message, several, selection, async |_, _, _| Ok(())).await;
                DeploymentError::all(failures)?;
                found
                    .into_iter()
                    .map(|(database, ())| database)
                    .at_most_one()
                    .map_err(|places| unavailable(address, format!("choose a database with --instance and --database from {}", places.format(", "))))?
            }
        }
        .ok_or_else(missing)?;
        let worked = run.bounded(async || self.operate(run, &database, &message, selection, &work).await).await.map_err(|error| error.during(format!("operate on {address} in {database}")))?;
        let result = worked.ok_or_else(missing)?;
        Ok((vec![(database, result)], Vec::new()))
    }

    // --- [DEAD_LETTERS]

    pub(crate) async fn observe_dead(
        &self,
        run: &Run,
        limit: NonZero<u16>,
        observe: impl AsyncFn(&Database, &[DeadLetterEvent]) -> Result<BTreeSet<Uuid>, DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let reading = stream::iter(self.databases()).map(async |database| {
            let progress = Notify::new();
            let mut scan = pin!(self.database(run, &database, async |connection, schema| {
                let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ").await?;
                let mut page: Vec<DeadLetterEvent> = Vec::new();
                loop {
                    page = schema.dead_letter_events(&mut *transaction, limit, page.last()).await?;
                    if page.is_empty() {
                        break;
                    }
                    progress.notify_one();
                    let accepted = match observe(&database, &page).await {
                        Ok(accepted) => accepted,
                        Err(error) => return Ok(Err(error)),
                    };
                    progress.notify_one();
                    if !accepted.is_empty() {
                        schema.release_dead_batch(&mut *transaction, page.iter().filter(|event| accepted.contains(&event.id))).await?;
                    }
                    if page.len() < usize::from(limit.get()) {
                        break;
                    }
                }
                transaction.commit().await?;
                Ok(Ok(()))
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

fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { address: Box::new(address.clone()), reason: reason.into() } }
