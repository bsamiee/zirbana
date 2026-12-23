use core::future::pending;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use sqlx::error::DatabaseError;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Attempts, Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, Scope};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Owner};
use zirbana_docker::Docker;
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::schema::{RelayWork, Schema};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, PORT, engine_role};
use zirbana_placement::services::{DeliveryMode, Instance};
use zirbana_postgres::Endpoints;

use crate::containers::with_loopback;
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::record::{InstanceRecord, Record};
use crate::services::postgres::{endpoints, recorded_roles};
use crate::{DeploymentError, DriverError};

pub const VARIABLE: &str = "ZIRBANA_OUTBOX_RELAY";
const SERVICE: &str = "daemon:outbox-relay";

#[derive(Debug)]
pub(crate) struct Routes {
    bindings: BTreeMap<(Name, String), BTreeSet<(Name, String)>>,
    postgres: BTreeSet<Name>,
}

#[derive(Deserialize, Serialize)]
struct Binding {
    port: NonZero<u16>,
    database: String,
    #[serde(serialize_with = "expose")]
    password: SecretString,
    homes: BTreeSet<(NonZero<u16>, String)>,
}

fn expose<S: Serializer>(value: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(value.expose_secret()) }

pub(crate) fn routes(instances: &[Instance], target: &Name) -> Result<Routes, DeploymentError> {
    let databases = instances.iter().flat_map(|instance| instance.shares.iter().filter(|share| share.kind.messages().next().is_some()).map(move |share| (instance, share)));
    let index = databases
        .clone()
        .flat_map(|(instance, share)| {
            share.kind.messages().filter_map(move |row| matches!(row.delivery, DeliveryMode::Stored { .. }).then_some((&row.name, (instance.name(), share.native_name.as_str()))))
        })
        .collect::<BTreeMap<_, _>>();
    let bindings = databases
        .map(|(instance, share)| {
            let homes = share
                .kind
                .messages()
                .filter(|row| matches!(row.delivery, DeliveryMode::Forwarded(_)))
                .map(|row| {
                    index.get(&row.name).map(|&(home, native_name)| (home.clone(), native_name.to_owned())).ok_or_else(|| DeploymentError::Unsupported {
                        target: target.clone(),
                        reason: format!("PostgreSQL work {} needs its home database on the same machine as {}", row.name, share.owner),
                    })
                })
                .collect::<Result<_, _>>()?;
            Ok::<_, DeploymentError>(((instance.name().clone(), share.native_name.clone()), homes))
        })
        .collect::<Result<_, _>>()?;
    let postgres = instances.iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(|instance| instance.name().clone()).collect();
    Ok(Routes { bindings, postgres })
}

impl Routes {
    fn historical<'record>(&'record self, record: &'record Record) -> impl Iterator<Item = (InstanceRecord<'record>, Vec<String>)> {
        self.postgres.iter().filter_map(|name| {
            let stored = record.stored(name).ok()?;
            let databases = recorded_roles(&[], stored.instance)
                .into_iter()
                .filter_map(|(database, roles)| stored.instance.share_secret(roles.additional.first()?, Generated::Password).is_some().then_some(database))
                .collect::<Vec<_>>();
            (!databases.is_empty()).then_some((stored, databases))
        })
    }

    pub(crate) fn needs_engine(&self, record: &Record) -> bool { !self.bindings.is_empty() || self.historical(record).next().is_some() }

    pub(crate) async fn retain(&mut self, docker: &Docker, record: &Record, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let observed = stream::iter(self.historical(record))
            .map(async |(stored, databases)| relay_work(docker, stored, databases).await)
            .buffered(bound.get())
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .flatten()
            .collect::<BTreeMap<_, _>>();
        for (source, work) in &observed {
            if work.local || !work.outbound.is_empty() {
                let homes = self.bindings.entry(source.clone()).or_default();
                for (queue, application) in &work.outbound {
                    let receivers = observed.iter().filter_map(|(home, state)| {
                        let Owner::App { app, .. } = record.instances.get(&home.0)?.share_owner(&home.1)? else { return None };
                        (home != source && app.name().as_ref() == application.as_str() && state.receivers.contains(queue)).then_some(home)
                    });
                    let home = receivers.clone().filter(|home| homes.contains(*home)).exactly_one().ok().or_else(|| receivers.exactly_one().ok());
                    match home {
                        Some(home) => {
                            homes.insert(home.clone());
                        }
                        None => tracing::warn!(queue, application, database = %source.1, "Outbox records remain in the source because their destination is unavailable"),
                    }
                }
            }
        }
        let destinations = self.bindings.values().flatten().cloned().collect::<BTreeSet<_>>();
        destinations.into_iter().for_each(|home| _ = self.bindings.entry(home).or_default());
        Ok(())
    }

    fn bound(&self, record: &Record) -> Result<Vec<Binding>, DeploymentError> {
        self.bindings
            .iter()
            .map(|((instance, database), targets)| {
                let stored = record.stored(instance)?;
                let password = stored.credential(&engine_role(database, EngineRole::Mover), Generated::Password)?.clone();
                let homes = targets.iter().map(|(home, native_name)| Ok((record.stored(home)?.port(PORT)?, native_name.clone()))).collect::<Result<_, DeploymentError>>()?;
                Ok(Binding { port: stored.port(PORT)?, database: database.clone(), password, homes })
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
            id: SERVICE.parse().map_err(PlanError::from)?,
            command: CommandLine { program, arguments: vec!["internal".to_owned(), "outbox-relay".to_owned()] },
            scope: Scope::System,
            env: values,
            keep: Supervision { start: Start::Boot, restart: Restart::OnFailure, attempts: Attempts::Unlimited, ready: None, .. },
            on: machine.clone(),
            ..
        };
        Ok(Some(daemon))
    }
}

async fn relay_work(docker: &Docker, stored: InstanceRecord<'_>, databases: Vec<String>) -> Result<Vec<((Name, String), RelayWork)>, DriverError> {
    let endpoints = endpoints(stored)?;
    with_loopback(docker, endpoints.server, async |server| {
        let endpoints = Endpoints { server, ..endpoints };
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
                Ok(work) => work.map_err(|source| DriverError::Queues { database: database.clone(), source })?,
                Err(source) if source.query().and_then(sqlx::Error::as_database_error).and_then(DatabaseError::code).as_deref() == Some("3D000") => None,
                Err(source) => return Err(source.into()),
            };
            observed.extend(work.map(|work| ((stored.name.clone(), database), work)));
        }
        Ok(observed)
    })
    .await
}

pub(crate) struct Maintenance {
    stop: CancellationToken,
    tasks: JoinSet<Result<(), DriverError>>,
}

impl Maintenance {
    fn start(bindings: &[Binding]) -> Result<Self, DeploymentError> {
        let opened = bindings
            .iter()
            .map(|bound| {
                let role = engine_role(&bound.database, EngineRole::Mover);
                let options = Endpoints { server: bound.port, administrator: &role, superuser: false, password: &bound.password, .. }.options(&bound.database).map_err(DriverError::from)?;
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
                let homes = binding.homes.iter().map(|(port, name)| load((*port, name.as_str()))).collect::<Result<Vec<_>, _>>()?;
                let (database, shutdown) = (binding.database.clone(), stop.child_token());
                Ok(async move { source.run(&homes, shutdown).await.map_err(|source| DriverError::Queues { database, source }) })
            })
            .collect::<Result<Vec<_>, io::Error>>()?;
        Ok(Self { stop, tasks: tasks.into_iter().collect() })
    }

    async fn next(&mut self) -> Option<Result<(), DriverError>> { self.tasks.join_next().await.map(|task| task.map_err(|error| DriverError::Io(error.into())).flatten()) }

    pub(crate) async fn wait(&mut self) -> Result<(), DeploymentError> {
        while let Some(result) = self.next().await {
            result?;
        }
        pending().await
    }

    pub(crate) async fn finish<T>(mut self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.stop.cancel();
        let mut failures = Vec::new();
        while let Some(settled) = self.next().await {
            failures.extend(settled.err());
        }
        DeploymentError::cleaned(result, NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors))))
    }
}

impl Drop for Maintenance {
    fn drop(&mut self) {
        self.stop.cancel();
        self.tasks.detach_all();
    }
}

pub async fn run(lifetime: &mut Run, encoded: &str) -> Result<(), DeploymentError> {
    let bindings = zirbana::decoding::read::<Vec<Binding>>(encoded.as_bytes())?;
    if bindings.is_empty() {
        return Ok(());
    }
    let mut work = Maintenance::start(&bindings)?;
    let result = lifetime.held(async || work.wait().await).await;
    work.finish(result).await
}
