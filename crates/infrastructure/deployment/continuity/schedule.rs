use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Builder;
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{DockerError, Host, Project};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{POOLER_PORT, PORT};
use zirbana_placement::services::Instance;
use zirbana_service_manager::supervision::{Scope, Stop};
use zirbana_service_manager::{Schedule, Service, ServiceId};

use super::{Backups, Coverage, Database, archive, databases, repository, saved};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::credentials::Secret;
use crate::host::Run;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{destination, engine_path};
use crate::machines::daemons::{manager, service_name};
use crate::ownership::project;
use crate::record::Record;
use crate::services::ServiceTarget;
use crate::worker::{Duty, VARIABLE};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    backend: Name,
    environment: Name,
    store: Store,
    schedule: BackupSchedule,
    databases: BTreeSet<Database>,
    record: Record,
    credentials: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn required<'declared>(named: &'declared Environment, instances: &[Instance]) -> Option<(&'declared Store, BackupSchedule, BTreeSet<Database>)> {
    let backups = named.backup.as_ref()?;
    let schedule = backups.schedule?;
    let databases = databases(instances);
    (!databases.is_empty()).then_some((&backups.store, schedule, databases))
}

pub(crate) fn name(project: &Project) -> String { service_name(&format!("backup-{project}")) }

pub(crate) fn service(
    (backend, environment): (&Name, &Name),
    wanted: Option<(&Store, BackupSchedule, BTreeSet<Database>)>,
    record: &Record,
    held: &BTreeMap<String, SecretString>,
) -> Result<Option<Service>, DeploymentError> {
    wanted
        .map(|(store, schedule, databases)| {
            let secret = Secret::from(store);
            let variables = secret.variables().chain(secret.ancillary_variables());
            let names = databases.iter().map(|database| &database.instance).collect::<BTreeSet<_>>();
            let instances = names
                .into_iter()
                .map(|name| {
                    let stored = record.stored(name)?;
                    let system_identifier = stored.instance.system_identifier.ok_or_else(|| PlanError::unrecorded(name))?;
                    let source = crate::record::Instance {
                        secrets: [(Generated::Password, stored.secret(Generated::Password)?.clone())].into(),
                        ports: [(PORT, stored.port(PORT)?), (POOLER_PORT, stored.port(POOLER_PORT)?)].into(),
                        system_identifier: Some(system_identifier),
                        ..crate::record::Instance::default()
                    };
                    Ok::<_, DeploymentError>((name.clone(), source))
                })
                .collect::<Result<_, _>>()?;
            let scheduled = Scheduled {
                backend: backend.clone(),
                environment: environment.clone(),
                store: store.clone(),
                schedule,
                databases,
                record: Record { instances },
                credentials: variables.filter_map(|name| Some((name.to_string(), held.get(name.as_ref())?.expose_secret().to_owned()))).collect(),
            };
            Ok(Service {
                id: ServiceId::new(name(&project(backend, environment)), Scope::System),
                program: engine_path(EngineHome::System).display().to_string(),
                arguments: Duty::command(),
                environment: [(VARIABLE.to_owned(), serde_json::to_string(&Duty::Archive(Box::new(scheduled)))?)].into(),
                schedule: Some(Schedule::Interval(schedule.every.into())),
                stop: Stop { signal: None, within: Duration::from_secs(90) },
                ..
            })
        })
        .transpose()
}

pub(crate) async fn schedule(
    machine: (&zirbana_ssh::Client, &Path),
    owner: (&Name, &Name),
    wanted: Option<(&Store, BackupSchedule, BTreeSet<Database>)>,
    record: &Record,
    held: &BTreeMap<String, SecretString>,
) -> Result<(), DeploymentError> {
    arrange(machine, &project(owner.0, owner.1), service(owner, wanted, record, held)?).await
}

pub(crate) async fn unschedule((connection, machine): (&zirbana_ssh::Client, &Name), project: &Project) -> Result<(), DeploymentError> {
    let resolved = destination(&Machine::from(connection.clone()), machine).await?;
    arrange((connection, &resolved.home), project, None).await
}

async fn arrange((connection, home): (&zirbana_ssh::Client, &Path), project: &Project, wanted: Option<Service>) -> Result<(), DeploymentError> {
    Ok(manager(Machine::from(connection.clone()), home).reconcile(&name(project), wanted.as_slice(), NonZero::<usize>::MIN).await?)
}

pub(crate) async fn run(lifetime: &Run, Scheduled { backend, environment, store, schedule, databases, record, credentials }: Scheduled) -> Result<Backups, DeploymentError> {
    if databases.is_empty() {
        return Err(DeploymentError::Unsupported { target: environment, reason: "the backup schedule names no database".to_owned() });
    }
    let lifetime = &lifetime.within(Some(schedule.every));
    let started = Timestamp::now();
    let id = Builder::from_unix_timestamp_millis(started.as_millisecond().cast_unsigned(), &UnwrapErr(SysRng).random()).into_uuid();
    let abandoned = started.saturating_sub(*schedule.every.as_ref()).map_err(std::io::Error::other)?;
    lifetime
        .bounded(async || {
            let socket = Path::new(SYSTEM_SOCKET);
            let docker = Host::socket(socket).answer().await?.ok_or_else(|| DockerError::Stopped { socket: socket.to_owned() })?;
            let accounts = Accounts::new(&credentials.into_iter().map(|(name, value)| (name, value.into())).collect(), true);
            let storage = repository((&backend, &environment), &store, &accounts).await?;
            let project = project(&backend, &environment);
            let archived = saved(Coverage { databases, ..Coverage::default() }, &storage, Some(schedule), NonZero::<usize>::MIN, async |database| {
                let target = ServiceTarget { docker: &docker, project: &project, stored: record.stored(&database.instance)?, bound: NonZero::<usize>::MIN };
                storage.discard_unfinished(&database.subject(), |_, initiated| initiated < abandoned).await?;
                archive(target, &storage, database, async || Ok(id)).await
            });
            Box::pin(archived).await
        })
        .await
}
