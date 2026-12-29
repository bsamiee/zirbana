use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, BACKUP_SANITIZED};
use zirbana::environment::{BackupSchedule, Environment};
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::{Capture, Expiry, Subject};
use zirbana_docker::Host;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine, ports};
use zirbana_placement::errors::IssuedValue;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_registry::{Client, credentials::AuthConfig};
use zirbana_service_manager::supervision::{Scope, Stop};
use zirbana_service_manager::{Schedule, Service, ServiceId, Timing};

use super::data::{self, Captured, Data};
use super::pruning::{self, Kept};
use super::sanitized::{self, Original, Place};
use super::{Backups, Folder, accounts, each, lock_end, lost_machine, repository, repository_as};
use crate::accounts::credentials::Secret;
use crate::containers::volumes::records::RecordedVolume;
use crate::host::Run;
use crate::host::duty::Duty;
use crate::host::ownership::project;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::engine_path;
use crate::machines::daemons::service_prefix;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::record::{self, Record, Volumes};
use crate::{DeploymentError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

const VARIABLE_SIZE: usize = 128 * 1024;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    backend: Name,
    pub(crate) environment: Name,
    store: Store,
    lock: Option<zirbana::quantities::Duration>,
    sources: Sources,
    pub(crate) record: Record,
    credentials: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Sources {
    Live(Vec<ArchiveSource>),
    Sanitized(BTreeMap<Address, Original>),
}

#[derive(Deserialize, Serialize)]
struct ArchiveSource {
    data: Data,
    subject: Subject,
    volume: Option<RecordedVolume>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Retention {
    backend: Name,
    pub(crate) environment: Name,
    store: Store,
    credential: zirbana::names::VariableName,
    kept: Vec<Kept>,
    credentials: Option<BTreeMap<String, String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLACEMENT]

pub(crate) fn volumes<'placed>(placement: &'placed Placement, machine: &'placed Id<{ Kind::Machine }>) -> impl Iterator<Item = Address> + 'placed {
    let managed = placement.resources.instances.iter().filter_map(|instance| instance.volume.as_ref()).collect::<BTreeSet<_>>();
    placement.resources.volumes.iter().filter(move |volume| volume.on == *machine && !managed.contains(&volume.id)).map(|volume| (&volume.id).into())
}

pub(crate) fn requires_writer(named: &Environment, instances: &[Instance], volumes: impl Iterator<Item = Address>) -> bool {
    named.backup.as_ref().is_some_and(|backup| backup.schedule.or(backup.sanitized).is_some()) && data::declared(instances, volumes).next().is_some()
}

pub(crate) fn requires_pruning(named: &Environment, machine: &Id<{ Kind::Machine }>) -> bool {
    named.backup.as_ref().and_then(|backup| backup.deletion.as_ref()?.on.as_ref()).is_some_and(|on| on == machine)
}

pub(crate) fn isolation(named: &Environment, placement: &Placement) -> Result<(), DeploymentError> {
    let target = named.backup.as_ref().and_then(|backup| backup.deletion.as_ref()?.on.as_ref());
    let conflicts = target.filter(|on| {
        let here = placement.resources.instances.iter().filter(|instance| instance.placed.machine() == Some(*on));
        data::declared(here, volumes(placement, on)).next().is_some()
    });
    conflicts.map_or(Ok(()), |on| {
        Err(zirbana::errors::Site::from(&named.id)
            .keys(&["backup", "deletion", "on"])
            .refuse(format!("{on} also writes archives. Run the retention worker on another machine or run backup prune from the operator"))
            .into())
    })
}

// --- [SERVICES]

pub(crate) fn service(operator: &Operator<'_>, named: &Environment, instances: &[Instance], volumes: impl IntoIterator<Item = Address>, state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
    let lost = lost_machine::pins(state)?;
    let sources = data::sources(data::declared(instances, volumes)).into_keys().filter(|data| data.covered(state) && !lost.awaits(data)).collect::<Vec<_>>();
    let policy = named.backup.as_ref().and_then(|backup| Some((backup, backup.schedule?)));
    policy
        .filter(|_| !sources.is_empty())
        .map(|(policy, schedule)| {
            let record = servers(state, sources.iter().filter_map(Data::instance))?;
            let credentials = Secret::from(&policy.store).supplied(&operator.accounts.credentials);
            let sources = sources.into_iter().map(|data| {
                let volume = data.retained(state)?.map(|retained| RecordedVolume::of(state, retained)).transpose()?;
                let subject = data.subject(state);
                Ok::<_, DeploymentError>(ArchiveSource { data, subject, volume })
            });
            let scheduled = Scheduled {
                backend: operator.document.backend.clone(),
                environment: named.id.name().clone(),
                store: policy.store.clone(),
                lock: policy.lock,
                sources: Sources::Live(sources.collect::<Result<_, _>>()?),
                record,
                credentials,
            };
            unit(operator, BACKUP, schedule, &Duty::Archive(scheduled))
        })
        .transpose()
}

pub(crate) async fn sanitized_service(operator: &Operator<'_>, named: &Environment, instances: &[Instance], state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
    let lost = lost_machine::pins(state)?;
    let originals = sanitized::originals(operator.host, operator.document, named, instances).await?;
    let originals = originals.into_iter().filter(|(_, original)| original.data.covered(state) && !lost.awaits(&original.data)).collect::<BTreeMap<_, _>>();
    let policy = named.backup.as_ref().and_then(|backup| Some((backup, backup.sanitized?)));
    policy
        .filter(|_| !originals.is_empty())
        .map(|(policy, schedule)| {
            let read = originals.values().filter(|original| original.data.owner().is_some()).filter_map(|original| original.data.instance());
            let record = servers(state, read)?;
            let scheduled = Scheduled {
                backend: operator.document.backend.clone(),
                environment: named.id.name().clone(),
                store: policy.store.clone(),
                lock: None,
                sources: Sources::Sanitized(originals),
                record,
                credentials: Secret::from(&policy.store).supplied(&operator.accounts.credentials),
            };
            let duty = Duty::Archive(scheduled);
            let size = duty.encode()?.len();
            (size < VARIABLE_SIZE).ok_or_else(|| {
                let reason = format!(
                    "the SQL of `sanitize` takes {size} bytes with its settings, and Linux gives a service less than {VARIABLE_SIZE}. Shorten it, or leave this out and run `backup create --sanitized`"
                );
                zirbana::errors::Site::from(&named.id).keys(&["backup", "sanitized"]).refuse(reason)
            })?;
            unit(operator, BACKUP_SANITIZED, schedule, &duty)
        })
        .transpose()
}

fn servers<'data>(state: &Snapshot, instances: impl IntoIterator<Item = &'data Name>) -> Result<Record, DeploymentError> {
    let servers = instances.into_iter().collect::<BTreeSet<_>>().into_iter().map(|instance| {
        let unissued = || PlanError::unissued(Segment::Instance(instance.clone()).into(), IssuedValue::Login);
        let stored = state.services.stored(instance).map_err(|_| unissued())?;
        let engine = stored.ownership()?.engine;
        let system_identifier = stored.instance.system_identifier;
        (engine != ServiceEngine::Postgres || system_identifier.is_some()).ok_or_else(unissued)?;
        let required = match engine {
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => [Generated::AccessKeyId, Generated::SecretAccessKey].as_slice(),
            _ => [Generated::Password].as_slice(),
        };
        let secrets = required.iter().map(|&word| Ok((word, stored.secret(word)?.clone()))).collect::<Result<_, RecordError>>()?;
        let credentials = record::Credentials { administrator: stored.instance.credentials.administrator.clone(), ..record::Credentials::default() };
        let server = record::Instance {
            secrets,
            ports: ports(engine).iter().map(|&port| Ok((port, stored.port(port)?))).collect::<Result<_, RecordError>>()?,
            credentials,
            system_identifier,
            ownership: stored.instance.ownership.clone(),
            ..record::Instance::default()
        };
        Ok::<_, DeploymentError>((instance.clone(), server))
    });
    Ok(Record { instances: servers.collect::<Result<_, _>>()? })
}

pub(crate) fn deletion_service(operator: &Operator<'_>, named: &Environment, placement: &Placement, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
    let policy = named.backup.as_ref().and_then(|backup| Some((backup, backup.deletion.as_ref()?, backup.schedule.into_iter().chain(backup.sanitized).min_by_key(|schedule| schedule.every)?)));
    policy
        .filter(|(_, deletion, _)| deletion.on.as_ref() == Some(machine))
        .map(|(backup, deletion, schedule)| {
            isolation(named, placement)?;
            let credentials = Secret::for_store(&backup.store, Some(&deletion.credential)).supplied(&operator.accounts.credentials);
            let retention = Retention {
                backend: operator.document.backend.clone(),
                environment: named.id.name().clone(),
                store: backup.store.clone(),
                credential: deletion.credential.clone(),
                kept: pruning::kept(operator.document, &placement.resources.instances, named, state, &BTreeSet::new()),
                credentials,
            };
            unit(operator, BACKUP_PRUNE, schedule, &Duty::Prune(retention))
        })
        .transpose()
}

fn unit(operator: &Operator<'_>, name: &str, schedule: BackupSchedule, duty: &Duty) -> Result<Service, DeploymentError> {
    let id = ServiceId::new(format!("{}{name}", service_prefix(&operator.project)), Scope::System);
    Ok(Service {
        schedule: Some(Schedule { timing: Timing::Interval(schedule.every.0), within: schedule.limit().into() }),
        stop: Stop { signal: None, within: Duration::from_secs(90) },
        ..duty.service(id, &engine_path(EngineHome::System))?
    })
}

// --- [RUNS]

pub(crate) async fn run(run: &Run, Scheduled { backend, environment, store, lock, sources, record, credentials }: Scheduled) -> Result<Backups, DeploymentError> {
    let (id, project) = (Uuid::now_v7(), &project(&backend, &environment));
    let connecting = async || {
        let docker = Host::socket(SYSTEM_SOCKET.as_ref()).ping().await?;
        let accounts = accounts(credentials);
        let destination = repository_as(&backend, &environment, Folder::Sanitized, &store, store.credential_scope(), &accounts).await?;
        Ok::<_, DeploymentError>((docker, repository(&backend, &environment, &store, &accounts).await?, destination))
    };
    let (docker, storage, destination) = &run.bounded(connecting).await?;
    let live = if let Sources::Live(sources) = &sources { sources.as_slice() } else { &[] };
    let volumes = live.iter().filter_map(|source| source.volume.as_ref()).map(|volume| (volume.point.clone(), volume.retained.clone()));
    let state = &Snapshot::from_storage(record, Volumes(volumes.collect()));
    let save = async |ArchiveSource { data, subject, volume }: &ArchiveSource| {
        let opened = data.open_recorded((docker, project), state, volume.as_ref(), NonZero::<usize>::MIN).await?;
        let Captured { at, contents, file } = opened.capture(|_| false, drop).await?;
        let capture = Capture { subject, id, captured: at, expiry: Expiry::Scheduled, description: &contents, file: file.path(), retain_until: lock.map(lock_end), .. };
        Ok(storage.save(capture).await?)
    };
    match &sources {
        Sources::Live(sources) => each(run, sources.iter().map(|source| (&source.data, &source.subject, source)), save).await,
        Sources::Sanitized(originals) => {
            let (registry, bound) = (Client::new(AuthConfig::default()), NonZero::<usize>::MIN);
            let place = Place { docker, project, registry: &registry, state, originals: storage, bound };
            let making = stream::iter(originals).then(async |(owner, original)| {
                let sanitizing = run.bounded(async || {
                    let (captured, cleared) = Box::pin(original.sanitize(place)).await?;
                    Ok::<_, DeploymentError>((sanitized::save(destination, owner, &captured, Expiry::Scheduled).await?, cleared))
                });
                (owner.clone(), sanitizing.await)
            });
            Box::pin(sanitized::collected(making)).await
        }
    }
}

pub(crate) async fn prune(run: &Run, Retention { backend, environment, store, credential, kept, credentials }: Retention) -> Result<pruning::Pruned, DeploymentError> {
    let accounts = accounts(credentials);
    let opening = stream::iter(kept).then(async |kept| Ok::<_, DeploymentError>((repository_as(&backend, &environment, kept.folder, &store, Some(&credential), &accounts).await?, kept)));
    let kept = run.bounded(async || opening.try_collect::<Vec<_>>().await).await?;
    pruning::expire(run, &kept, true).await
}
