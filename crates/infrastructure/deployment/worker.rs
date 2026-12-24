use core::fmt;
use core::future::pending;
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use sqlx::error::DatabaseError;
use sqlx::postgres::PgConnectOptions;
use zirbana::app::process::{Attempts, Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, OUTBOX_RELAY, Scope};
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_docker::Docker;
use zirbana_jobs::postgres::schema::{QueueWork, RelayWork, RemoteQueue, Schema};
use zirbana_jobs::postgres::{OutboxRelay, RelayGroup};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, PORT, engine_role};
use zirbana_placement::services::{DeliveryMode, Instance, Share, ShareKind, resource_name};
use zirbana_postgres::Endpoints;

use crate::containers::with_loopback;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::record::{InstanceRecord, Record};
use crate::services::postgres::{endpoints, recorded_roles};
use crate::{DeploymentError, DriverError};

// --- [VALUES] --------------------------------------------------------------------------

pub const VARIABLE: &str = "ZIRBANA_OUTBOX_RELAY";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Routes {
    bindings: BTreeMap<Database, BTreeMap<String, Database>>,
    postgres: BTreeSet<Name>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Database {
    instance: Name,
    name: String,
}

impl fmt::Display for Database {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { write!(formatter, "{}/{}", self.instance, self.name) }
}

#[derive(Deserialize, Serialize)]
struct Binding {
    port: NonZero<u16>,
    database: String,
    #[serde(serialize_with = "expose")]
    password: SecretString,
    homes: Vec<Home>,
}

impl Binding {
    fn options(&self) -> Result<PgConnectOptions, DriverError> {
        let role = engine_role(&self.database, EngineRole::Mover);
        Ok(Endpoints { server: self.port, administrator: &role, superuser: false, password: &self.password, .. }.options(&self.database)?)
    }
}

#[derive(Deserialize, Serialize)]
struct Home {
    port: NonZero<u16>,
    database: String,
    queues: BTreeSet<String>,
}

fn expose<S: Serializer>(value: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(value.expose_secret()) }

pub(crate) struct Relays(RelayGroup<String>);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

fn messages(kind: &ShareKind) -> impl Iterator<Item = (String, &DeliveryMode)> {
    let sets = match kind {
        ShareKind::Database { queues, streams, .. } => Some([(ServiceKind::Queue, queues), (ServiceKind::Stream, streams)]),
        ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_) => None,
    };
    sets.into_iter().flatten().flat_map(|(service, items)| items.iter().map(move |item| (resource_name(&item.name, service), &item.delivery)))
}

fn databases<'definition>(instances: impl IntoIterator<Item = &'definition Instance>) -> impl Iterator<Item = (Database, &'definition Share)> {
    instances.into_iter().flat_map(|instance| {
        let messaging = instance.shares.iter().filter(|share| share.kind.messages().next().is_some());
        messaging.map(|share| (Database { instance: instance.name().clone(), name: share.native_name.clone() }, share))
    })
}

fn historical<'record>(instances: impl IntoIterator<Item = &'record Name>, record: &'record Record) -> impl Iterator<Item = (InstanceRecord<'record>, Vec<String>)> {
    instances.into_iter().filter_map(|name| {
        let stored = record.stored(name).ok()?;
        let databases = recorded_roles(&[], stored.instance)
            .into_iter()
            .filter_map(|(database, roles)| stored.instance.share_secret(roles.additional.first()?, Generated::Password).is_some().then_some(database))
            .collect::<Vec<_>>();
        (!databases.is_empty()).then_some((stored, databases))
    })
}

async fn observed<'record>(
    databases: impl Iterator<Item = (InstanceRecord<'record>, Vec<String>)>,
    bound: NonZero<usize>,
    read: impl AsyncFn(InstanceRecord<'record>, Vec<String>) -> Result<Vec<(Database, RelayWork)>, DriverError>,
) -> Result<BTreeMap<Database, RelayWork>, DriverError> {
    let read = &read;
    let databases = stream::iter(databases).map(async |(stored, names)| read(stored, names).await).buffered(bound.get()).try_collect::<Vec<_>>().await?;
    Ok(databases.into_iter().flatten().collect())
}

async fn relay_work(endpoints: Endpoints<'_>, instance: &Name, databases: Vec<String>) -> Result<Vec<(Database, RelayWork)>, DriverError> {
    let schema = Schema::default();
    let mut observed = Vec::new();
    for name in databases {
        let found = Box::pin(endpoints.with_session(&name, async |connection| {
            Ok(match schema.is_installed(&mut *connection).await {
                Ok(true) => schema.relay_work(connection).await.map(Some),
                Ok(false) => Ok(None),
                Err(source) => Err(source),
            })
        }))
        .await;
        match found {
            Ok(Ok(work)) => observed.extend(work.map(|work| (Database { instance: instance.clone(), name }, work))),
            Ok(Err(source)) => return Err(DriverError::Queues { database: name, source }),
            Err(source) if source.query().and_then(sqlx::Error::as_database_error).and_then(DatabaseError::code).as_deref() == Some("3D000") => {}
            Err(source) => return Err(source.into()),
        }
    }
    Ok(observed)
}

fn home(RemoteQueue { database, .. }: &RemoteQueue) -> Option<Database> {
    let database = database.as_ref()?;
    Some(Database { instance: database.instance.parse().ok()?, name: database.name.clone() })
}

fn receiver<'held>(observed: &'held BTreeMap<Database, RelayWork>, queue: &str, destination: &RemoteQueue) -> Option<&'held Database> {
    let (home, work) = observed.get_key_value(&home(destination)?)?;
    work.queues.get(queue)?.destination.is_none().then_some(home)
}

pub(crate) async fn draining_receivers<'record>(
    instances: impl IntoIterator<Item = &'record Instance> + Clone,
    record: &'record Record,
    bound: NonZero<usize>,
) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> {
    let declared = databases(instances.clone()).flat_map(|(database, share)| messages(&share.kind).map(move |(queue, delivery)| (database.clone(), queue, delivery))).collect::<Vec<_>>();
    let names = instances.into_iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(Instance::name);
    let observed = &observed(historical(names, record), bound, async |stored, databases| relay_work(endpoints(stored)?, stored.name, databases).await).await?;
    let holders = declared.iter().flat_map(|(database, queue, delivery)| {
        let is_active = observed.get(database).and_then(|work| work.queues.get(queue)).is_some_and(|held| held.destination.is_none() && !held.retired);
        let holds = move |held: &QueueWork, holder: &Database| match (&held.destination, delivery) {
            (None, DeliveryMode::Forwarded(_)) => holder == database,
            (None, DeliveryMode::Stored { .. }) => holder != database && !is_active,
            (Some(destination), DeliveryMode::Forwarded(app)) => holder == database && destination.app != app.name().as_ref(),
            (Some(destination), DeliveryMode::Stored { .. }) => holder == database || home(destination).as_ref() != Some(database),
        };
        observed.iter().filter(move |(holder, work)| work.queues.get(queue).is_some_and(|held| held.retained && holds(held, holder))).map(move |(holder, _)| (queue, holder))
    });
    let holders = holders.collect::<BTreeSet<_>>();
    match holders.first() {
        None => {
            let publishing = observed.values().flat_map(|work| &work.queues).filter(|(_, held)| held.publishing);
            let homes = publishing.filter_map(|(queue, held)| receiver(observed, queue, held.destination.as_ref()?));
            Ok(grouped(homes.map(|home| (home.instance.clone(), [home.name.clone()]))))
        }
        Some((_, first)) => Err(DeploymentError::Unsupported {
            target: first.instance.clone(),
            reason: format!(
                "PostgreSQL work cannot move while messages, receipts or progress remain ({}). Keep each home, or remove the queue and declare it again once they finish",
                holders.iter().format_with(", ", |(queue, holder), out| out(&format_args!("{queue} in {holder}"))),
            ),
        }),
    }
}

// --- [ROUTES]

pub(crate) fn routes(instances: &[Instance], target: &Name) -> Result<Routes, DeploymentError> {
    let receivers = databases(instances)
        .flat_map(|(database, share)| messages(&share.kind).filter_map(move |(name, mode)| matches!(mode, DeliveryMode::Stored { .. }).then(|| (name, database.clone()))))
        .collect::<BTreeMap<_, _>>();
    let bindings = databases(instances)
        .map(|(source, share)| {
            let homes = messages(&share.kind)
                .filter(|(_, mode)| matches!(mode, DeliveryMode::Forwarded(_)))
                .map(|(queue, _)| {
                    let home = receivers.get(&queue).ok_or_else(|| DeploymentError::Unsupported {
                        target: target.clone(),
                        reason: format!("PostgreSQL work {queue} needs its home database on the same machine as {}", share.owner),
                    })?;
                    Ok::<_, DeploymentError>((queue, home.clone()))
                })
                .collect::<Result<_, _>>()?;
            Ok::<_, DeploymentError>((source, homes))
        })
        .collect::<Result<_, _>>()?;
    let postgres = instances.iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(|instance| instance.name().clone()).collect();
    Ok(Routes { bindings, postgres })
}

impl Routes {
    pub(crate) fn needs_engine(&self, record: &Record) -> bool { !self.bindings.is_empty() || historical(&self.postgres, record).next().is_some() }

    pub(crate) async fn retain(&mut self, docker: &Docker, record: &Record, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let observed = observed(historical(&self.postgres, record), bound, async |stored, databases| {
            let endpoints = endpoints(stored)?;
            with_loopback(docker, endpoints.server, async |server| relay_work(Endpoints { server, ..endpoints }, stored.name, databases).await).await
        })
        .await?;
        for (source, work) in &observed {
            let outbound = work.queues.iter().filter_map(|(queue, held)| Some((queue, held.destination.as_ref().filter(|_| held.retained)?))).collect::<Vec<_>>();
            if work.local || !outbound.is_empty() {
                let homes = self.bindings.entry(source.clone()).or_default();
                for (queue, destination) in outbound {
                    match (homes.entry(queue.clone()), receiver(&observed, queue, destination)) {
                        (Entry::Occupied(route), Some(home)) if route.get() == home => {}
                        (Entry::Occupied(_), _) =>
                            return Err(DeploymentError::Unsupported {
                                target: source.instance.clone(),
                                reason: format!("PostgreSQL work {queue} in {} cannot use the declared destination while its earlier delivery remains unresolved", source.name),
                            }),
                        (Entry::Vacant(route), Some(home)) => drop(route.insert(home.clone())),
                        (Entry::Vacant(_), None) =>
                            tracing::warn!(queue, application = %destination.app, database = %source.name, "Outbox records remain in the source because their destination is unavailable"),
                    }
                }
            }
        }
        let destinations = self.bindings.values().flat_map(|routes| routes.values().cloned()).collect::<BTreeSet<_>>();
        destinations.into_iter().for_each(|home| _ = self.bindings.entry(home).or_default());
        Ok(())
    }

    fn bound(&self, record: &Record) -> Result<Vec<Binding>, DeploymentError> {
        self.bindings
            .iter()
            .map(|(source, routes)| {
                let stored = record.stored(&source.instance)?;
                let password = stored.credential(&engine_role(&source.name, EngineRole::Mover), Generated::Password)?.clone();
                let destinations = grouped::<_, _, BTreeSet<_>>(routes.iter().map(|(queue, home)| (home, [queue.clone()])));
                let homes = destinations
                    .into_iter()
                    .map(|(home, queues)| Ok(Home { port: record.stored(&home.instance)?.port(PORT)?, database: home.name.clone(), queues }))
                    .collect::<Result<_, DeploymentError>>()?;
                Ok(Binding { port: stored.port(PORT)?, database: source.name.clone(), password, homes })
            })
            .collect()
    }

    pub(crate) fn start(&self, record: &Record) -> Result<Relays, DeploymentError> { Relays::start(&self.bound(record)?) }

    pub(crate) fn daemon(
        &self,
        machine: &Id<{ Kind::Machine }>,
        record: &Record,
        version: &str,
    ) -> Result<Option<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>>, DeploymentError> {
        let encoded = self.bound(record)?;
        if encoded.is_empty() {
            return Ok(None);
        }
        let executable = EngineHome::System.path(Location::Engine { version });
        let program = executable.to_str().ok_or(io::ErrorKind::InvalidInput).map_err(io::Error::from)?.parse().map_err(PlanError::from)?;
        let work = serde_json::to_string(&encoded)?;
        let values =
            [(VARIABLE, work), ("ZIRBANA_LOG", "warn".to_owned())].into_iter().map(|(name, value)| name.parse().map(|name| (name, value)).map_err(PlanError::from)).collect::<Result<_, _>>()?;
        let daemon = Daemon {
            id: Id::parse_name(OUTBOX_RELAY).map_err(PlanError::from)?,
            command: CommandLine { program, arguments: vec!["internal".to_owned(), OUTBOX_RELAY.to_owned()] },
            scope: Scope::System,
            env: values,
            keep: Supervision { start: Start::Boot, restart: Restart::OnFailure, attempts: Attempts::Unlimited, ready: None, .. },
            on: machine.clone(),
            ..
        };
        Ok(Some(daemon))
    }
}

// --- [RELAYS]

impl Relays {
    fn start(bindings: &[Binding]) -> Result<Self, DeploymentError> {
        let opened = bindings.iter().map(|binding| Ok(((binding.port, binding.database.as_str()), binding.options()?))).collect::<Result<BTreeMap<_, _>, DriverError>>()?;
        let load = |port: NonZero<u16>, name: &str| {
            opened.get(&(port, name)).cloned().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("PostgreSQL work has no database {name} on port {port}")))
        };
        let relays = bindings.iter().map(|Binding { port, database, homes, .. }| {
            let relay = homes.iter().try_fold(OutboxRelay::new(load(*port, database)?, Schema::default()), |relay, home| {
                let refused = |source| DriverError::Queues { database: database.clone(), source };
                relay.with_destination(load(home.port, &home.database)?, Schema::default(), home.queues.iter().map(String::as_str)).map_err(refused)
            })?;
            Ok::<_, DriverError>((format!("{database} on port {port}"), relay))
        });
        Ok(Self(RelayGroup::start(relays.collect::<Result<Vec<_>, _>>()?)))
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let failures = self.0.stop().await.into_iter().map(|((_, database), source)| DriverError::Queues { database, source }).collect();
        DeploymentError::cleaned(result, NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors))))
    }
}

pub async fn run(lifetime: &mut Run, encoded: &str) -> Result<(), DeploymentError> {
    let relays = Relays::start(&zirbana::decoding::read::<Vec<Binding>>(encoded.as_bytes())?)?;
    let result = lifetime.held(async || pending().await).await;
    relays.finish(result).await
}
