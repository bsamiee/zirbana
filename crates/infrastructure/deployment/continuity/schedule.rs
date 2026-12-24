use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use jiff::Timestamp;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::{Builder, Version};
use zirbana::environment::{BackupPolicy, Environment};
use zirbana::names::Name;
use zirbana::provider::ExistingBucket;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{DockerError, Host, Project};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::PORT;
use zirbana_placement::services::Instance;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Schedule, ScheduledService, ServiceId};

use super::{BackupError, Backups, Coverage, Database, databases, postgres, repository, saved};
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

// --- [VALUES] --------------------------------------------------------------------------

pub const VARIABLE: &str = "ZIRBANA_BACKUP";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
struct Scheduled {
    backend: Name,
    environment: Name,
    bucket: ExistingBucket,
    policy: BackupPolicy,
    databases: BTreeSet<Database>,
    record: Record,
    credentials: BTreeMap<String, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn required<'declared>(named: &'declared Environment, instances: &[Instance]) -> Option<(&'declared ExistingBucket, BackupPolicy, BTreeSet<Database>)> {
    let (bucket, policy) = (named.backup.as_ref()?, named.backup_policy?);
    let databases = databases(instances);
    (!databases.is_empty()).then_some((bucket, policy, databases))
}

pub(crate) async fn schedule(
    machine: (&zirbana_ssh::Client, &Path),
    (backend, environment): (&Name, &Name),
    wanted: Option<(&ExistingBucket, BackupPolicy, BTreeSet<Database>)>,
    record: &Record,
    held: &BTreeMap<String, SecretString>,
) -> Result<(), DeploymentError> {
    let scheduled = wanted
        .map(|(bucket, policy, databases)| {
            let secret = Secret::from(bucket);
            let variables = secret.variables().chain(secret.ancillary_variables());
            let names = databases.iter().map(|database| &database.instance).collect::<BTreeSet<_>>();
            let instances = names
                .into_iter()
                .map(|name| {
                    let stored = record.stored(name)?;
                    let system_identifier = stored.instance.system_identifier.ok_or_else(|| PlanError::unrecorded(name))?;
                    let source = crate::record::Instance {
                        secrets: [(Generated::Password, stored.secret(Generated::Password)?.clone())].into(),
                        ports: [(PORT, stored.port(PORT)?)].into(),
                        system_identifier: Some(system_identifier),
                        ..crate::record::Instance::default()
                    };
                    Ok::<_, DeploymentError>((name.clone(), source))
                })
                .collect::<Result<_, _>>()?;
            Ok::<_, DeploymentError>(Scheduled {
                backend: backend.clone(),
                environment: environment.clone(),
                bucket: bucket.clone(),
                policy,
                databases,
                record: Record { instances },
                credentials: variables.filter_map(|name| Some((name.to_string(), held.get(name.as_ref())?.expose_secret().to_owned()))).collect(),
            })
        })
        .transpose()?;
    arrange(machine, &project(backend, environment), scheduled.as_ref()).await
}

pub(crate) async fn unschedule((connection, machine): (&zirbana_ssh::Client, &Name), project: &Project) -> Result<(), DeploymentError> {
    let resolved = destination(&Machine::from(connection.clone()), machine).await?;
    arrange((connection, &resolved.home), project, None).await
}

async fn arrange((connection, home): (&zirbana_ssh::Client, &Path), project: &Project, wanted: Option<&Scheduled>) -> Result<(), DeploymentError> {
    let services = manager(Machine::from(connection.clone()), home);
    let id = ServiceId::new(service_name(&format!("backup-{project}")), Scope::System);
    services.recover(&id.name, NonZero::<usize>::MIN).await?;
    let change = match wanted {
        Some(scheduled) => {
            let service = ScheduledService {
                id,
                schedule: Schedule::Interval(scheduled.policy.every.into()),
                program: engine_path(EngineHome::System).display().to_string(),
                arguments: ["internal", "backup"].map(str::to_owned).into(),
                environment: [(VARIABLE.to_owned(), serde_json::to_string(scheduled)?)].into(),
                working_directory: None,
                background: false,
            };
            services.plan_schedule(&service).await?
        }
        None => services.plan_schedule_removal(id).await?,
    };
    Ok(services.apply_change(&change).await?)
}

pub async fn run(lifetime: &mut Run, encoded: &str) -> Result<Backups, DeploymentError> {
    let Scheduled { backend, environment, bucket, policy, databases, record, credentials } = zirbana::decoding::read(encoded.as_bytes())?;
    if databases.is_empty() {
        return Err(BackupError::NoDatabases(environment).into());
    }
    lifetime.bound(Some(policy.every));
    let deadline = lifetime.deadline();
    let started = Timestamp::now();
    let id = Builder::from_unix_timestamp_millis(started.as_millisecond().cast_unsigned(), &UnwrapErr(SysRng).random()).into_uuid();
    let cutoff = started.saturating_sub(*policy.every.as_ref()).map_err(std::io::Error::other)?.as_millisecond().max(0).cast_unsigned();
    let expired = Builder::from_unix_timestamp_millis(cutoff, &[0; 10]).into_uuid();
    lifetime
        .bounded(async || {
            let socket = Path::new(SYSTEM_SOCKET);
            let docker = Host::socket(socket).answer().await?.ok_or_else(|| DockerError::Stopped { socket: socket.to_owned() })?;
            let accounts = Accounts::new(&credentials.into_iter().map(|(name, value)| (name, value.into())).collect(), true);
            let storage = repository((&backend, &environment), &bucket, &accounts).await?;
            let project = project(&backend, &environment);
            let archived = saved(Coverage { databases, ..Coverage::default() }, &storage, Some(policy), async |database| {
                let target = ServiceTarget { docker: &docker, project: &project, stored: record.stored(&database.instance)?, bound: NonZero::<usize>::MIN };
                let subject = database.subject();
                storage.discard_unfinished(&subject, |pending| pending.get_version() == Some(Version::SortRand) && pending < expired).await?;
                let (captured, file) = Box::pin(postgres::capture(target, &database.name, deadline)).await?;
                captured.portable()?;
                Ok(storage.save(&subject, id, &captured, file.path()).await?)
            });
            Box::pin(archived).await
        })
        .await
}
