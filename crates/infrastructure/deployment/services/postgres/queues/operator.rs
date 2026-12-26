use core::num::NonZero;
use core::pin::pin;
use std::collections::BTreeSet;

use futures::{StreamExt, stream};
use itertools::Itertools;
use sqlx::{Connection, PgConnection};
use tokio::sync::Notify;
use uuid::Uuid;
use zirbana::app::App;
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

pub(crate) struct Queues<'state, 'project> {
    pub(crate) operator: &'state Operator<'project>,
    pub(crate) state: &'state Snapshot,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Receiving,
    Forwarding,
    Both,
}

#[derive(Clone, Copy)]
pub(crate) enum Selection {
    One(Direction),
    All(Direction),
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
    fn accepts(&self, database: &Database, direction: Direction) -> bool {
        match direction {
            Direction::Receiving => self.receiver.as_ref().is_none_or(|home| home == database),
            Direction::Forwarding => matches!(&self.publisher, Publisher::Any) || matches!(&self.publisher, Publisher::App(Some(home)) if home == database),
            Direction::Both => self.accepts(database, Direction::Receiving) || self.accepts(database, Direction::Forwarding),
        }
    }

    fn holds(&self, database: &Database, direction: Direction, queue: &StoredQueue) -> bool {
        let (is_stream, role) = match queue.definition.location {
            QueueLocation::Remote { is_stream, .. } => (is_stream, Direction::Forwarding),
            QueueLocation::Local { stream, .. } => (stream.is_some(), Direction::Receiving),
        };
        (self.logical.kind() == Kind::Stream) == is_stream && (matches!(direction, Direction::Both) || direction == role) && self.accepts(database, role)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        session(service.postgres()?.endpoints, &database.name, async |connection| work(connection, &schema).await).await
    }

    fn on_machine(&self, database: &Database, machine: &Name) -> bool {
        self.operator.environment.map_or_else(|| self.operator.name() == *machine, |_| self.state.home(&database.instance) == Some(machine))
    }

    fn apps(&self) -> impl Iterator<Item = &App> {
        let selected = self.operator.environment.and_then(|environment| environment.apps.as_ref());
        self.operator.document.apps.iter().filter(move |app| selected.is_none_or(|apps| apps.contains(&app.id)))
    }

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
                let requested = self.apps().find(|app| app.id.name() == name).and_then(|app| {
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
            (Selection::One(Direction::Receiving), None, None) => {
                let owning = self.state.record(&logical).and_then(|record| record.standing.as_ref()?.work.get("in")).map(serde_path_to_error::deserialize).transpose()?;
                self.home(owning.as_ref().unwrap_or(&logical))
            }
            _ => None,
        };
        Ok(Message { logical, machine, receiver, publisher })
    }

    fn candidates(&self, message: &Message<'_>, selected: Option<&Database>, direction: Direction) -> impl Iterator<Item = Database> {
        self.databases().filter(move |database| {
            selected.is_none_or(|selected| selected == database) && message.machine.is_none_or(|machine| self.on_machine(database, machine)) && message.accepts(database, direction)
        })
    }

    async fn operate<T>(
        &self,
        run: &Run,
        database: &Database,
        message: &Message<'_>,
        direction: Direction,
        work: &impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<Option<T>, DeploymentError> {
        self.database(run, database, async |connection, schema| {
            let mut transaction = connection.begin().await?;
            let queue = schema.lock_queue_at(&mut transaction, &message.logical.to_string()).await?;
            let Some(queue) = queue.filter(|queue| message.holds(database, direction, queue)) else { return Ok(None) };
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
        selected: Option<&Database>,
        direction: Direction,
        read: impl AsyncFn(&mut PgConnection, &Schema, &str) -> Result<T, JobsError>,
    ) -> Result<(Vec<(Database, T)>, Vec<DeploymentError>), DeploymentError> {
        let reading = stream::iter(self.candidates(message, selected, direction)).map(async |database| match self.operate(run, &database, message, direction, &read).await {
            Ok(answer) => Ok(answer.map(|value| (database, value))),
            Err(error) if selected.is_none() && is_gone(&error) => Ok(None),
            Err(error) => Err(error),
        });
        let (found, failures): (Vec<_>, Vec<_>) = run.bounded(async || Ok::<_, DeploymentError>(reading.buffered(run.parallel.get()).collect::<Vec<_>>().await)).await?.into_iter().partition_result();
        Ok((found.into_iter().flatten().collect(), failures))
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
        let direction = match selection {
            Selection::All(direction) => return self.read(run, &message, selected, direction, work).await,
            Selection::One(direction) => direction,
        };
        let places = match self.candidates(&message, selected, direction).at_most_one() {
            Ok(only) => only.into_iter().collect::<Vec<_>>(),
            Err(_) => {
                let (found, failures) = self.read(run, &message, selected, direction, async |_, _, _| Ok(())).await?;
                DeploymentError::all(failures)?;
                found.into_iter().map(|(database, ())| database).collect()
            }
        };
        let database = places.into_iter().exactly_one().map_err(|others| match others.format(", ").to_string() {
            none if none.is_empty() => unavailable(address, "no recorded database holds this queue or stream"),
            several => unavailable(address, format!("choose a database with --instance and --database from {several}")),
        })?;
        let worked = run.bounded(async || self.operate(run, &database, &message, direction, &work).await).await?;
        let result = worked.ok_or_else(|| unavailable(address, format!("{database} does not hold this queue or stream in the requested role")))?;
        Ok((vec![(database, result)], Vec::new()))
    }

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

fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { address: Box::new(address.clone()), reason: reason.into() } }
