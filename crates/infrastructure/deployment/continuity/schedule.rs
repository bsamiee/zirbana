use core::future::ready;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use futures::{StreamExt, stream};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana_backup::Capture;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Host, Project};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::services::Instance;
use zirbana_postgres::pgbouncer;
use zirbana_postgres::server::PORT;
use zirbana_service_manager::supervision::{Scope, Stop};
use zirbana_service_manager::{Schedule, Service, ServiceId, Timing};

use super::{Backups, Coverage, Database, Failure, capture, repository, saved};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::credentials::Secret;
use crate::host::Run;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::{manager, service_name};
use crate::ownership::project;
use crate::record::{self, Record};
use crate::services::ServiceTarget;
use crate::worker::{Duty, VARIABLE};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const TIMER: &str = "backup";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    backend: Name,
    pub(crate) environment: Name,
    store: Store,
    schedule: BackupSchedule,
    databases: BTreeSet<Database>,
    record: Record,
    credentials: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn required<'declared>(named: &'declared Environment, instances: &[Instance]) -> Option<(&'declared Store, BackupSchedule, BTreeSet<Database>)> {
    let backups = named.backup.as_ref()?;
    let databases = Coverage::of(instances).databases;
    Some((&backups.store, backups.schedule?, databases)).filter(|(.., databases)| !databases.is_empty())
}

pub(crate) fn name(project: &Project) -> String { service_name(&format!("{TIMER}-{project}")) }

pub(crate) fn service(backend: &Name, named: &Environment, instances: &[Instance], record: &Record, held: &BTreeMap<String, SecretString>) -> Result<Option<Service>, DeploymentError> {
    let wanted = required(named, instances).map(|(store, schedule, databases)| {
        let secret = Secret::from(store);
        let variables = secret.variables().chain(secret.ancillary_variables());
        let sources = databases.iter().map(|database| &database.instance).collect::<BTreeSet<_>>().into_iter().map(|instance| {
            let stored = record.stored(instance)?;
            let source = record::Instance {
                secrets: [(Generated::Password, stored.secret(Generated::Password)?.clone())].into(),
                ports: [(PORT, stored.port(PORT)?), (pgbouncer::PORT, stored.port(pgbouncer::PORT)?)].into(),
                system_identifier: Some(stored.instance.system_identifier.ok_or_else(|| PlanError::unrecorded(instance))?),
                ..record::Instance::default()
            };
            Ok::<_, DeploymentError>((instance.clone(), source))
        });
        let sources = Record { instances: sources.collect::<Result<_, _>>()? };
        let credentials = variables.filter_map(|name| Some((name.to_string(), held.get(name.as_ref())?.expose_secret().to_owned()))).collect();
        let scheduled = Scheduled { backend: backend.clone(), environment: named.id.name().clone(), store: store.clone(), schedule, databases, record: sources, credentials };
        Ok::<_, DeploymentError>(Service {
            id: ServiceId::new(name(&project(backend, named.id.name())), Scope::System),
            program: engine_path(EngineHome::System).display().to_string(),
            arguments: Duty::command(),
            environment: [(VARIABLE.to_owned(), serde_json::to_string(&Duty::Archive(Box::new(scheduled)))?)].into(),
            schedule: Some(Schedule { timing: Timing::Interval(schedule.every.0), within: schedule.limit().into() }),
            stop: Stop { signal: None, within: Duration::from_secs(90) },
            ..
        })
    });
    wanted.transpose()
}

pub(crate) async fn schedule(
    machine: &Machine,
    home: &Path,
    backend: &Name,
    named: &Environment,
    instances: &[Instance],
    record: &Record,
    held: &BTreeMap<String, SecretString>,
) -> Result<(), DeploymentError> {
    arrange(machine, home, &project(backend, named.id.name()), service(backend, named, instances, record, held)?).await
}

pub(crate) async fn unschedule(machine: &Machine, home: &Path, project: &Project) -> Result<(), DeploymentError> { arrange(machine, home, project, None).await }

async fn arrange(machine: &Machine, home: &Path, project: &Project, wanted: Option<Service>) -> Result<(), DeploymentError> {
    Ok(manager(machine.clone(), home).reconcile(&name(project), wanted.as_slice(), NonZero::<usize>::MIN).await?)
}

pub(crate) async fn run(run: &Run, Scheduled { backend, environment, store, schedule, databases, record, credentials }: Scheduled) -> Result<Backups, DeploymentError> {
    (!databases.is_empty()).ok_or_else(|| DeploymentError::Unsupported { target: environment.clone(), reason: "the backup schedule names no database".to_owned() })?;
    let (id, project) = (Uuid::now_v7(), &project(&backend, &environment));
    let connecting = async || {
        let docker = Host::socket(SYSTEM_SOCKET.as_ref()).answer().await?;
        let accounts = Accounts::new(&credentials.into_iter().map(|(name, value)| (name, value.into())).collect(), true);
        Ok::<_, DeploymentError>((docker, repository(&backend, &environment, &store, &accounts).await?))
    };
    let (docker, storage) = &run.bounded(connecting).await?;
    let save = async |database: &Database| {
        let target = ServiceTarget { docker, project, stored: record.stored(&database.instance)?, bound: NonZero::<usize>::MIN };
        let (captured, file) = capture(target, &database.name).await?;
        Ok(storage.save(Capture { subject: &database.subject(), id, captured: captured.captured, description: &captured, file: file.path(), retain_until: None }).await?)
    };
    let discarding = stream::iter(&databases).map(async |database| {
        let subject = database.subject();
        let discarding = storage.discard_unfinished(&subject, |upload, _| upload != id && upload.get_version_num() == id.get_version_num(), run.parallel);
        let discarded = run.bounded(async || discarding.await.map_err(DeploymentError::from)).await;
        discarded.err().map(|source| Failure::new(database.clone(), source))
    });
    let discarding = discarding.buffered(run.parallel.get()).filter_map(ready).collect::<Vec<_>>();
    let coverage = Coverage { databases: databases.clone(), ..Coverage::default() };
    let (report, left) = tokio::join!(Box::pin(saved(run, coverage, storage, Some(schedule.keep), save)), discarding);
    let report = report?;
    Ok(Backups { failures: report.failures.into_iter().chain(left).collect(), ..report })
}
