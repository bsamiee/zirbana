use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::daemon::{BACKUP, BACKUP_PRUNE};
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind};
use zirbana_backup::{Capture, Subject};
use zirbana_docker::Host;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine, ports};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_service_manager::supervision::{Scope, Stop};
use zirbana_service_manager::{Schedule, Service, ServiceId, Timing};

use super::data::{self, Data};
use super::{Backups, Database, Failure, capture, databases, each, lock_end, lost_machine, pruning, repository, repository_as};
use crate::accounts::credentials::Secret;
use crate::accounts::{Accounts, Secrets};
use crate::host::Run;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::service_prefix;
use crate::operator::Operator;
use crate::ownership::project;
use crate::record::{self, Record, Volumes};
use crate::services::ServiceTarget;
use crate::state::Snapshot;
use crate::worker::{Duty, VARIABLE};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    backend: Name,
    pub(crate) environment: Name,
    store: Store,
    lock: Option<zirbana::quantities::Duration>,
    databases: BTreeSet<Database>,
    data: Vec<(Data, Subject)>,
    pub(crate) record: Record,
    volumes: Volumes,
    credentials: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Retention {
    backend: Name,
    pub(crate) environment: Name,
    store: Store,
    credential: zirbana::names::VariableName,
    schedule: BackupSchedule,
    subjects: BTreeSet<Subject>,
    credentials: Option<BTreeMap<String, String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn volumes<'placed>(placement: &'placed Placement, machine: &'placed Id<{ Kind::Machine }>) -> impl Iterator<Item = Address> + 'placed {
    let managed = placement.resources.instances.iter().filter_map(|instance| instance.volume.as_ref()).collect::<BTreeSet<_>>();
    placement.resources.volumes.iter().filter(move |volume| volume.on == *machine && !managed.contains(&volume.id)).map(|volume| (&volume.id).into())
}

pub(crate) fn requires_writer(named: &Environment, instances: &[Instance], has_volumes: bool) -> bool {
    named.backup.as_ref().is_some_and(|backup| backup.schedule.is_some()) && (has_volumes || databases(instances).next().is_some() || data::buckets(instances).next().is_some())
}

pub(crate) fn requires_pruning(named: &Environment, machine: &Id<{ Kind::Machine }>) -> bool {
    named.backup.as_ref().and_then(|backup| backup.deletion.as_ref()?.on.as_ref()).is_some_and(|on| on == machine)
}

pub(crate) fn isolation(named: &Environment, placement: &Placement) -> Result<(), DeploymentError> {
    let target = named.backup.as_ref().and_then(|backup| backup.deletion.as_ref()?.on.as_ref());
    let conflicts = target.filter(|on| {
        let here = placement.resources.instances.iter().filter(|instance| instance.placed.machine() == Some(*on));
        volumes(placement, on).next().is_some() || databases(here.clone()).next().is_some() || data::buckets(here).next().is_some()
    });
    conflicts.map_or(Ok(()), |on| {
        Err(zirbana::errors::Site::from(&named.id)
            .keys(&["backup", "deletion", "on"])
            .refuse(format!("{on} also writes archives. Run the retention worker on another machine or run backup prune from the operator"))
            .into())
    })
}

pub(crate) fn service(operator: &Operator<'_>, named: &Environment, instances: &[Instance], volumes: impl IntoIterator<Item = Address>, state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
    let lost = lost_machine::pins(state)?;
    let databases = databases(instances).map(|(database, _)| database).filter(|database| !lost.databases.contains_key(database)).collect::<BTreeSet<_>>();
    let data = data::subjects(instances, volumes).filter(|data| data.covered(state) && !lost.resources.contains_key(data.owner())).collect::<BTreeSet<_>>();
    let policy = named.backup.as_ref().and_then(|backup| Some((backup, backup.schedule?)));
    policy
        .filter(|_| !databases.is_empty() || !data.is_empty())
        .map(|(policy, schedule)| {
            let bucket_servers = data.iter().filter_map(|data| match data {
                Data::Bucket { instance, .. } => Some(instance),
                Data::Volume(_) => None,
            });
            let sources = databases.iter().map(|database| &database.instance).chain(bucket_servers).collect::<BTreeSet<_>>().into_iter().map(|instance| {
                let stored = state.services.stored(instance)?;
                let engine = stored.ownership()?.engine;
                let system_identifier = stored.instance.system_identifier;
                (engine != ServiceEngine::Postgres || system_identifier.is_some()).ok_or_else(|| PlanError::unrecorded(instance))?;
                let required = match engine {
                    ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => [Generated::AccessKeyId, Generated::SecretAccessKey].as_slice(),
                    _ => [Generated::Password].as_slice(),
                };
                let secrets = required.iter().map(|&word| Ok((word, stored.secret(word)?.clone()))).collect::<Result<_, RecordError>>()?;
                let credentials = record::Credentials { administrator: stored.instance.credentials.administrator.clone(), ..record::Credentials::default() };
                let source = record::Instance {
                    secrets,
                    ports: ports(engine).iter().map(|&port| Ok((port, stored.port(port)?))).collect::<Result<_, RecordError>>()?,
                    credentials,
                    system_identifier,
                    ownership: stored.instance.ownership.clone(),
                    ..record::Instance::default()
                };
                Ok::<_, DeploymentError>((instance.clone(), source))
            });
            let record = Record { instances: sources.collect::<Result<_, _>>()? };
            let selected = data
                .iter()
                .filter_map(|data| match data {
                    Data::Volume(owner) => Some(state.volumes.of(owner)),
                    Data::Bucket { .. } => None,
                })
                .flatten()
                .map(|(point, kept)| (point.clone(), kept.clone()))
                .collect();
            let credentials = Secret::from(&policy.store).supplied(&operator.accounts.credentials);
            let data = data
                .into_iter()
                .map(|source| {
                    let subject = data::subject(&data::archived_owner(state, source.owner()));
                    (source, subject)
                })
                .collect();
            let scheduled = Scheduled {
                backend: operator.document.backend.clone(),
                environment: named.id.name().clone(),
                store: policy.store.clone(),
                lock: policy.lock,
                databases,
                data,
                record,
                volumes: Volumes(selected),
                credentials,
            };
            unit(operator, BACKUP, schedule, &Duty::Archive(Box::new(scheduled)))
        })
        .transpose()
}

pub(crate) fn deletion_service(operator: &Operator<'_>, named: &Environment, placement: &Placement, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
    let scheduled = named.backup.as_ref().and_then(|backup| Some((backup, backup.schedule?, backup.deletion.as_ref()?)));
    scheduled
        .filter(|(_, _, deletion)| deletion.on.as_ref() == Some(machine))
        .map(|(backup, schedule, deletion)| {
            isolation(named, placement)?;
            let subjects = pruning::subjects(&placement.resources.instances, named, state, &BTreeSet::new());
            let credentials = Secret::for_store(&backup.store, Some(&deletion.credential)).supplied(&operator.accounts.credentials);
            let retention = Retention {
                backend: operator.document.backend.clone(),
                environment: named.id.name().clone(),
                store: backup.store.clone(),
                credential: deletion.credential.clone(),
                schedule,
                subjects,
                credentials,
            };
            unit(operator, BACKUP_PRUNE, schedule, &Duty::Prune(Box::new(retention)))
        })
        .transpose()
}

fn unit(operator: &Operator<'_>, name: &str, schedule: BackupSchedule, duty: &Duty) -> Result<Service, DeploymentError> {
    Ok(Service {
        id: ServiceId::new(format!("{}{name}", service_prefix(&operator.project)), Scope::System),
        program: engine_path(EngineHome::System).display().to_string(),
        arguments: Duty::command(),
        environment: [(VARIABLE.to_owned(), serde_json::to_string(duty)?)].into(),
        schedule: Some(Schedule { timing: Timing::Interval(schedule.every.0), within: schedule.limit().into() }),
        stop: Stop { signal: None, within: Duration::from_secs(90) },
        ..
    })
}

pub(crate) async fn run(run: &Run, Scheduled { backend, environment, store, lock, databases, data, record, volumes, credentials }: Scheduled) -> Result<Backups, DeploymentError> {
    let (id, project) = (Uuid::now_v7(), &project(&backend, &environment));
    let connecting = async || {
        let docker = Host::socket(SYSTEM_SOCKET.as_ref()).answer().await?;
        let accounts = accounts(credentials);
        Ok::<_, DeploymentError>((docker, repository(&backend, &environment, &store, &accounts).await?))
    };
    let (docker, storage) = &run.bounded(connecting).await?;
    let state = Snapshot::from_storage(record, volumes);
    let save = async |database: &Database| {
        run.bounded(async || {
            let target = ServiceTarget { docker, project, stored: state.services.stored(&database.instance)?, bound: NonZero::<usize>::MIN };
            let (source, file) = capture(target, &database.name).await?;
            Ok(storage
                .save(Capture { subject: &database.subject(), id, captured: source.captured(), is_scheduled: true, description: &source, file: file.path(), retain_until: lock.map(lock_end) })
                .await?)
        })
        .await
    };
    let data = stream::iter(&data)
        .map(async |(source, subject)| {
            let saving = async {
                let (captured, description, file) = source.open(run, docker, project, &state).await?.capture().await?;
                Ok(storage.save(Capture { subject, id, captured, is_scheduled: true, description: &description, file: file.path(), retain_until: lock.map(lock_end) }).await?)
            };
            let saved = run.bounded(async || saving.await).await;
            Ok::<_, DeploymentError>(DeploymentError::contained(saved)?.map_err(|error| Failure::new(source.subject(), error)))
        })
        .buffered(run.parallel.get())
        .try_collect::<Vec<_>>();
    let (databases, data) = tokio::join!(Box::pin(each(run, &databases, save)), data);
    let (databases, data) = crate::errors::both(databases, data)?;
    let (saved, failures): (Vec<_>, Vec<_>) = data.into_iter().partition_result();
    Ok(Backups { archives: databases.0.into_iter().chain(saved).collect(), failures: databases.1.into_iter().chain(failures).collect(), ..Backups::default() })
}

pub(crate) async fn prune(run: &Run, Retention { backend, environment, store, credential, schedule, subjects, credentials }: Retention) -> Result<pruning::Pruned, DeploymentError> {
    let accounts = accounts(credentials);
    let storage = run.bounded(async || repository_as(&backend, &environment, &store, Some(&credential), &accounts).await).await?;
    pruning::expire(run, &storage, &subjects, schedule, true).await
}

fn accounts(credentials: Option<BTreeMap<String, String>>) -> Accounts {
    let ambient = credentials.is_none();
    Secrets::new(credentials.into_iter().flatten().map(|(name, value)| (name, value.into())).collect(), ambient).accounts()
}
