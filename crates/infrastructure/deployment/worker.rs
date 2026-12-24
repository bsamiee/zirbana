use core::future::pending;
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use sqlx::error::DatabaseError;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Attempts, Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, OUTBOX_RELAY, Scope};
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Owner};
use zirbana_docker::Docker;
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::schema::{RelayWork, RemoteDatabase, RemoteQueue, Schema};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, PORT, engine_role};
use zirbana_placement::services::{DeliveryMode, Instance, Share, ShareKind, resource_name};
use zirbana_postgres::Endpoints;

use crate::DeploymentError;
use crate::containers::with_loopback;
use crate::continuity::Backups;
use crate::continuity::schedule::{self, Scheduled};
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::record::{InstanceRecord, Record};
use crate::services::postgres::{endpoints, recorded_roles};

pub const VARIABLE: &str = "ZIRBANA_MAINTENANCE";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Duty {
    Relay(Vec<Binding>),
    Archive(Box<Scheduled>),
}

impl Duty {
    pub(crate) fn command() -> Vec<String> { ["internal", "maintain"].map(str::to_owned).into() }
}

#[derive(Debug)]
pub(crate) struct Routes {
    bindings: BTreeMap<Database, BTreeMap<String, Database>>,
    postgres: BTreeSet<Name>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct QueueActivity {
    pub(crate) draining: bool,
    pub(crate) previous_destinations: BTreeMap<String, (String, RemoteDatabase)>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Database {
    instance: Name,
    name: String,
}

impl Database {
    fn matches(&self, database: &RemoteDatabase) -> bool { database.instance == self.instance.as_ref() && database.name == self.name }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Binding {
    port: NonZero<u16>,
    database: String,
    #[serde(serialize_with = "expose")]
    password: SecretString,
    homes: Vec<Home>,
}

#[derive(Deserialize, Serialize)]
struct Home {
    port: NonZero<u16>,
    database: String,
    queues: BTreeSet<String>,
}

fn expose<S: Serializer>(value: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(value.expose_secret()) }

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
    read: impl AsyncFn(InstanceRecord<'record>, Vec<String>) -> Result<Vec<(Database, Option<RelayWork>)>, DeploymentError>,
) -> Result<BTreeMap<Database, Option<RelayWork>>, DeploymentError> {
    let read = &read;
    let databases = stream::iter(databases).map(async |(stored, names)| read(stored, names).await).buffered(bound.get()).try_collect::<Vec<_>>().await?;
    Ok(databases.into_iter().flatten().collect())
}

pub(crate) fn unobserved_receivers(record: &Record, unavailable: impl Fn(&Name, &str) -> bool) -> BTreeSet<String> {
    let unavailable = &unavailable;
    record
        .instances
        .iter()
        .flat_map(|(instance, held)| {
            held.shares.keys().filter_map(move |name| {
                let Owner::App { app, .. } = held.share_owner(name)? else { return None };
                (unavailable(instance, name) && held.share_secret(&engine_role(name, EngineRole::Mover), Generated::Password).is_some()).then(|| app.name().to_string())
            })
        })
        .collect()
}

pub(crate) async fn queue_activity<'record>(
    instances: impl IntoIterator<Item = &'record Instance> + Clone,
    record: &'record Record,
    omitted: &BTreeSet<String>,
    bound: NonZero<usize>,
) -> Result<BTreeMap<Name, BTreeMap<String, QueueActivity>>, DeploymentError> {
    let declared = databases(instances.clone()).flat_map(|(database, share)| messages(&share.kind).map(move |(queue, delivery)| (database.clone(), queue, delivery))).collect::<Vec<_>>();
    let names = instances.into_iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(Instance::name);
    let observed = observed(historical(names, record), bound, async |stored, databases| relay_work(endpoints(stored)?, stored.name, databases).await).await?;
    let mut unavailable = unobserved_receivers(record, |instance, name| !observed.contains_key(&Database { instance: instance.clone(), name: name.to_owned() }));
    unavailable.extend(omitted.iter().cloned());
    let observed_work = observed.iter().filter_map(|(database, work)| Some((database, work.as_ref()?)));
    let outbound = observed_work.clone().flat_map(|(source, work)| work.outbound.iter().map(move |(queue, destination)| (queue, (source, destination)))).into_group_map();
    let holders = declared.iter().flat_map(|(database, queue, delivery)| {
        let held = observed.get_key_value(database).and_then(|(database, work)| Some((database, work.as_ref()?)));
        let here = held.filter(|(_, work)| match delivery {
            DeliveryMode::Forwarded(app) => work.retained.contains(queue) || work.outbound.get(queue).is_some_and(|former| former.app != app.name().as_ref()),
            DeliveryMode::Stored { .. } => work.outbound.contains_key(queue),
        });
        let is_moving = matches!(delivery, DeliveryMode::Stored { .. }) && held.is_none_or(|(_, work)| !work.active.contains(queue));
        let former = observed_work.clone().filter(move |(home, work)| is_moving && *home != database && work.retained.contains(queue));
        let pending = outbound.get(queue).map_or(&[][..], Vec::as_slice);
        let (observed, unavailable) = (&observed, &unavailable);
        let redirected = pending.iter().filter(move |(source, destination)| {
            matches!(delivery, DeliveryMode::Stored { .. })
                && match &destination.database {
                    Some(previous) => !database.matches(previous),
                    None => receiver(observed, record, unavailable, source, queue, destination).is_none_or(|previous| previous != database),
                }
        });
        here.into_iter().chain(former).map(move |(holder, _)| (queue, holder)).chain(redirected.map(move |(source, _)| (queue, *source)))
    });
    let holders = holders.collect::<BTreeSet<_>>();
    match holders.first() {
        None => {
            let mut activity = BTreeMap::<Name, BTreeMap<String, QueueActivity>>::new();
            for (source, work) in observed_work {
                let publishing = work.publishing.iter().filter(|(queue, _)| !work.outbound.contains_key(*queue));
                for (queue, destination) in work.outbound.iter().chain(publishing) {
                    let Some(home) = receiver(&observed, record, &unavailable, source, queue, destination) else { continue };
                    if destination.database.is_none() {
                        let source = activity.entry(source.instance.clone()).or_default().entry(source.name.clone()).or_default();
                        let database = RemoteDatabase { instance: home.instance.to_string(), name: home.name.clone() };
                        source.previous_destinations.insert(queue.clone(), (destination.app.clone(), database));
                    }
                    if work.publishing.contains_key(queue) {
                        activity.entry(home.instance.clone()).or_default().entry(home.name.clone()).or_default().draining = true;
                    }
                }
            }
            Ok(activity)
        }
        Some((_, first)) => Err(DeploymentError::Unsupported {
            target: first.instance.clone(),
            reason: format!(
                "PostgreSQL work cannot move while messages, receipts or progress remain ({}). Keep each home, or remove the queue and declare it again once they finish",
                holders.iter().format_with(", ", |(queue, Database { instance, name }), out| out(&format_args!("{queue} in {instance}/{name}"))),
            ),
        }),
    }
}

fn receiver<'held>(
    observed: &'held BTreeMap<Database, Option<RelayWork>>,
    record: &Record,
    unavailable: &BTreeSet<String>,
    source: &Database,
    queue: &str,
    destination: &RemoteQueue,
) -> Option<&'held Database> {
    let unread = destination.database.is_none() && unavailable.contains(&destination.app);
    let receivers = observed.iter().filter_map(|(home, state)| {
        let Owner::App { app, .. } = record.instances.get(&home.instance)?.share_owner(&home.name)? else { return None };
        (home != source && destination.database.as_ref().is_none_or(|database| home.matches(database)) && app.name().as_ref() == destination.app && state.as_ref()?.receivers.contains(queue))
            .then_some(home)
    });
    (!unread).then(|| receivers.exactly_one().ok()).flatten()
}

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

    pub(crate) async fn retain(&mut self, docker: &Docker, record: &Record, bound: NonZero<usize>, in_scope: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let observed = observed(historical(&self.postgres, record), bound, async |stored, databases| {
            let endpoints = endpoints(stored)?;
            with_loopback(docker, endpoints.server, async |server| relay_work(Endpoints { server, ..endpoints }, stored.name, databases).await).await
        })
        .await?;
        let unavailable = unobserved_receivers(record, |instance, name| in_scope(instance) && !observed.contains_key(&Database { instance: instance.clone(), name: name.to_owned() }));
        for (source, work) in observed.iter().filter_map(|(source, work)| Some((source, work.as_ref()?))) {
            if work.local || !work.outbound.is_empty() {
                let homes = self.bindings.entry(source.clone()).or_default();
                for (queue, destination) in &work.outbound {
                    let home = receiver(&observed, record, &unavailable, source, queue, destination);
                    match (homes.entry(queue.clone()), home) {
                        (Entry::Occupied(route), Some(home)) if route.get() == home => {}
                        (Entry::Occupied(_), _) =>
                            return Err(DeploymentError::Unsupported {
                                target: source.instance.clone(),
                                reason: format!("PostgreSQL work {queue} in {} cannot use the declared destination while its earlier delivery remains unresolved", source.name),
                            }),
                        (Entry::Vacant(route), Some(home)) => {
                            route.insert(home.clone());
                        }
                        (Entry::Vacant(_), None) =>
                            tracing::warn!(queue, application = %destination.app, database = %source.name, "Outbox records remain in the source because their destination is unavailable or ambiguous"),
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

    pub(crate) fn start(&self, record: &Record) -> Result<Maintenance, DeploymentError> { Maintenance::start(&self.bound(record)?) }

    pub(crate) fn daemon(
        &self,
        machine: &Id<{ Kind::Machine }>,
        record: &Record,
        version: &str,
    ) -> Result<Option<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>>, DeploymentError> {
        let bindings = self.bound(record)?;
        if bindings.is_empty() {
            return Ok(None);
        }
        let executable = EngineHome::System.path(Location::Engine { version });
        let program = executable.to_str().ok_or(io::ErrorKind::InvalidInput).map_err(io::Error::from)?.parse()?;
        let work = serde_json::to_string(&Duty::Relay(bindings))?;
        let values =
            [(VARIABLE, work), ("ZIRBANA_LOG", "warn".to_owned())].into_iter().map(|(name, value)| name.parse().map(|name| (name, value)).map_err(PlanError::from)).collect::<Result<_, _>>()?;
        let daemon = Daemon {
            id: Id::parse_name(OUTBOX_RELAY)?,
            command: CommandLine { program, arguments: Duty::command() },
            scope: Scope::System,
            env: values,
            keep: Supervision { start: Start::Boot, restart: Restart::OnFailure, attempts: Attempts::Unlimited, ready: None, .. },
            on: machine.clone(),
            ..
        };
        Ok(Some(daemon))
    }
}

async fn relay_work(endpoints: Endpoints<'_>, instance: &Name, databases: Vec<String>) -> Result<Vec<(Database, Option<RelayWork>)>, DeploymentError> {
    let schema = Schema::default();
    let mut observed = Vec::new();
    for database in databases {
        let found = Box::pin(endpoints.with_session(&database, async |connection| {
            let work = match schema.is_installed(&mut *connection).await {
                Ok(true) => schema.relay_work(connection).await.map(Some),
                Ok(false) => Ok(None),
                Err(source) => Err(source),
            };
            Ok(work)
        }))
        .await;
        let work = match found {
            Ok(work) => work.map_err(|source| DeploymentError::Queues { database: database.clone(), source })?,
            Err(source) if source.query().and_then(sqlx::Error::as_database_error).and_then(DatabaseError::code).as_deref() == Some("3D000") => None,
            Err(source) => return Err(source.into()),
        };
        observed.push((Database { instance: instance.clone(), name: database }, work));
    }
    Ok(observed)
}

pub(crate) struct Maintenance {
    stop: CancellationToken,
    tasks: JoinSet<Result<(), DeploymentError>>,
}

impl Maintenance {
    fn start(bindings: &[Binding]) -> Result<Self, DeploymentError> {
        let opened = bindings
            .iter()
            .map(|bound| {
                let role = engine_role(&bound.database, EngineRole::Mover);
                let options = Endpoints { server: bound.port, administrator: &role, superuser: false, password: &bound.password, .. }.options(&bound.database)?;
                Ok(((bound.port, bound.database.as_str()), OutboxRelay::new(options, Schema::default())))
            })
            .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        let stop = CancellationToken::new();
        let tasks = bindings
            .iter()
            .map(|binding| {
                let load = |(port, name): (NonZero<u16>, &str)| {
                    opened.get(&(port, name)).cloned().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("PostgreSQL work has no database {name} on port {port}")))
                };
                let source = load((binding.port, binding.database.as_str()))?;
                let homes = binding.homes.iter().map(|home| load((home.port, &home.database)).map(|relay| relay.destination(home.queues.iter().map(String::as_str)))).collect::<Result<Vec<_>, _>>()?;
                let (database, shutdown) = (binding.database.clone(), stop.child_token());
                Ok(async move { source.run(&homes, shutdown).await.map_err(|source| DeploymentError::Queues { database, source }) })
            })
            .collect::<Result<Vec<_>, io::Error>>()?;
        Ok(Self { stop, tasks: tasks.into_iter().collect() })
    }

    async fn next(&mut self) -> Option<Result<(), DeploymentError>> { self.tasks.join_next().await.map(|task| task.map_err(|error| io::Error::from(error).into()).flatten()) }

    pub(crate) async fn wait(&mut self) -> DeploymentError {
        loop {
            match self.next().await {
                Some(Err(failure)) => break failure,
                Some(Ok(())) => (),
                None => pending().await,
            }
        }
    }

    pub(crate) async fn finish<T>(mut self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.stop.cancel();
        let mut failures = Vec::new();
        while let Some(settled) = self.next().await {
            failures.extend(settled.err());
        }
        DeploymentError::cleaned(result, DeploymentError::all(failures))
    }
}

impl Drop for Maintenance {
    fn drop(&mut self) {
        self.stop.cancel();
        self.tasks.detach_all();
    }
}

pub async fn maintain(run: &Run, encoded: &str) -> Result<Option<Backups>, DeploymentError> {
    match zirbana::decoding::read(encoded.as_bytes())? {
        Duty::Archive(scheduled) => schedule::run(run, *scheduled).await.map(Some),
        Duty::Relay(bindings) => {
            let mut work = Maintenance::start(&bindings)?;
            let result = run.held(async || Err(work.wait().await)).await;
            work.finish(result).await.map(|()| None)
        }
    }
}
