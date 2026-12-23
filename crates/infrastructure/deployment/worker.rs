use core::future::pending;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, Serializer};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Attempts, Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, Scope};
use zirbana::host::paths::{EngineHome, Location};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::catalog::postgres::{EngineRole, PORT, engine_role};
use zirbana_placement::services::{Home, Instance};
use zirbana_postgres::Endpoints;
use zirbana_state::record::Record;

use crate::host::Run;
use crate::shares::RecordError;
use crate::{DeploymentError, DriverError};

pub const VARIABLE: &str = "ZIRBANA_OUTBOX_RELAY";
const SERVICE: &str = "daemon:outbox-relay";

#[derive(Debug)]
pub(crate) struct Routes(BTreeMap<(Name, String), BTreeSet<(Name, String)>>);

#[derive(Deserialize, Serialize)]
struct Binding {
    port: NonZero<u16>,
    database: String,
    #[serde(serialize_with = "expose")]
    password: SecretString,
    homes: BTreeSet<(NonZero<u16>, String)>,
}

fn expose<S: Serializer>(value: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(value.expose_secret()) }

fn endpoint<'record>(record: &'record Record, instance: &Name) -> Result<(&'record zirbana_state::record::Instance, NonZero<u16>), DeploymentError> {
    let held = record.instances.get(instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
    let port = held.ports.get(&PORT).copied().ok_or_else(|| RecordError::Port { instance: instance.clone(), port: PORT })?;
    Ok((held, port))
}

pub(crate) fn routes(instances: &[Instance], target: &Name) -> Result<Routes, DeploymentError> {
    let databases = instances.iter().flat_map(|instance| instance.shares.iter().filter(|share| share.kind.work().next().is_some()).map(move |share| (instance, share)));
    let index = databases
        .clone()
        .flat_map(|(instance, share)| share.kind.work().filter_map(move |row| matches!(row.home, Home::Here { .. }).then_some((&row.name, (instance.name(), share.spelling.as_str())))))
        .collect::<BTreeMap<_, _>>();
    databases
        .map(|(instance, share)| {
            let homes = share
                .kind
                .work()
                .filter(|row| matches!(row.home, Home::There(_)))
                .map(|row| {
                    index.get(&row.name).map(|&(home, spelling)| (home.clone(), spelling.to_owned())).ok_or_else(|| DeploymentError::Unsupported {
                        target: target.clone(),
                        reason: format!("PostgreSQL work {} needs its home database on the same machine as {}", row.name, share.owner),
                    })
                })
                .collect::<Result<_, _>>()?;
            Ok(((instance.name().clone(), share.spelling.clone()), homes))
        })
        .collect::<Result<_, _>>()
        .map(Routes)
}

impl Routes {
    pub(crate) const fn is_empty(&self) -> bool { self.0.is_empty() }

    fn bound(&self, record: &Record) -> Result<Vec<Binding>, DeploymentError> {
        self.0
            .iter()
            .map(|((instance, database), targets)| {
                let (held, port) = endpoint(record, instance)?;
                let role = engine_role(database, EngineRole::Mover);
                let password =
                    held.share_secret(&role, Generated::Password).cloned().ok_or_else(|| RecordError::TenantSecret { instance: instance.clone(), tenant: role, word: Generated::Password })?;
                let homes = targets.iter().map(|(home, spelling)| Ok((endpoint(record, home)?.1, spelling.clone()))).collect::<Result<_, DeploymentError>>()?;
                Ok(Binding { port, database: database.clone(), password, homes })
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
        let refused = |refusal| PlanError::Refused(NEVec::new(refusal));
        let executable = EngineHome::System.path(Location::Engine { version });
        let program = executable.to_str().ok_or(io::ErrorKind::InvalidInput).map_err(io::Error::from)?.parse().map_err(refused)?;
        let work = serde_json::to_string(&encoded)?;
        let values = [(VARIABLE, work), ("ZIRBANA_LOG", "warn".to_owned())].into_iter().map(|(name, value)| name.parse().map(|name| (name, value)).map_err(refused)).collect::<Result<_, _>>()?;
        let daemon = Daemon {
            id: SERVICE.parse().map_err(refused)?,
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
