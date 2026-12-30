use core::fmt::Display;
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::join, stream};
use itertools::{Itertools, chain};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::backups::{self, ArchiveDeletion, BackupSchedule, Continuous};
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_backup::{Capture, Expiry, Subject};
use zirbana_docker::Host;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Instance;
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_registry::{Client, credentials::AuthConfig};
use zirbana_service_manager::supervision::Stop;
use zirbana_service_manager::{Schedule, Service, Timing, Trigger};

use super::archiving;
use super::data::{self, Captured};
use super::pruning;
use super::sanitized::{self, Original, Place};
use super::{Backups, accounts, each, lock_end, lost_machine, repository, repository_as};
use crate::accounts::credentials::Secret;
use crate::containers::volumes::records::RecordedVolume;
use crate::definition::disclosure::Withheld;
use crate::errors::Surrounding;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::project;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{DOCKER, engine_path};
use crate::machines::daemons::unit_place;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::record::{self, Cluster, Engine, Location, Member, MemberRecord, Record};
use crate::state::volumes::Volumes;
use crate::state::work::continuity::Data;
use crate::state::work::duties::{self, ArchiveFolder};
use crate::{DeploymentError, RecordError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    backend: Name,
    environment: Name,
    store: Store,
    lock: Option<zirbana::quantities::Duration>,
    sources: Sources,
    pub(crate) record: Record,
    credentials: Option<BTreeMap<String, String>>,
}

impl Duty for Scheduled {
    const NAME: &'static str = HostDuty::Backup.into_str();

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError> {
        let environment = self.environment.clone();
        answered(&environment, archive(run, self).await, output, Backups::failures)
    }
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
    environment: Name,
    stores: Vec<RetainedStore>,
    protected: BTreeSet<Subject>,
}

#[derive(Deserialize, Serialize)]
struct RetainedStore {
    store: Store,
    credential: zirbana::names::VariableName,
    credentials: Option<BTreeMap<String, String>>,
    is_former: bool,
    kept: BTreeMap<ArchiveFolder, duties::Retention>,
    servers: Option<(Continuous, BTreeSet<Name>)>,
}

impl RetainedStore {
    fn former_store(&self) -> Option<Withheld<Store>> { self.is_former.then(|| self.store.clone().into()) }

    async fn expiring(&self, (backend, environment): (&Name, &Name), protected: &BTreeSet<Subject>) -> Result<Vec<pruning::Expiring>, DeploymentError> {
        let accounts = accounts(self.credentials.clone());
        let opening = stream::iter(&self.kept).then(async |(&folder, retention)| {
            let repository = repository_as(backend, environment, folder, &self.store, Some(&self.credential), &accounts).await?;
            let subjects = if self.is_former { pruning::found(&repository, |subject| folder != ArchiveFolder::Backups || !protected.contains(subject)).await? } else { retention.subjects.clone() };
            Ok::<_, DeploymentError>(pruning::Expiring { former_store: self.former_store(), folder, repository, retention: duties::Retention { schedule: retention.schedule, subjects } })
        });
        opening.try_collect().await
    }

    async fn expiry(&self, place @ (backend, environment): (&Name, &Name)) -> Result<Option<archiving::Expiry>, DeploymentError> {
        let Some((continuous, served)) = &self.servers else { return Ok(None) };
        let (accounts, credential) = (accounts(self.credentials.clone()), Some(&self.credential));
        let docker = Host::socket(SYSTEM_SOCKET.as_ref()).answer(Ready::within().into()).await?;
        let leases = repository_as(backend, environment, ArchiveFolder::Continuous, &self.store, credential, &accounts).await?;
        archiving::Expiry::open((docker, leases), (place, (&self.store, credential, continuous), &accounts), served.clone(), self.former_store()).await.map(Some)
    }
}

impl Duty for Retention {
    const NAME: &'static str = HostDuty::BackupPrune.into_str();

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError> {
        let environment = self.environment.clone();
        answered(&environment, prune(run, self).await, output, pruning::Pruned::failures)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLACEMENT]

pub(crate) fn volumes<'placed>(placement: &'placed Placement, machine: &'placed Id<{ Kind::Machine }>) -> impl Iterator<Item = Address> + 'placed {
    let managed = placement.resources.instances.iter().filter_map(|instance| instance.volume.as_ref()).collect::<BTreeSet<_>>();
    let archived = placement.resources.volumes.iter().filter(move |volume| volume.shared_filesystem().is_none() && !managed.contains(&volume.id));
    archived.filter(move |volume| volume.on.iter().find_map(ComputeTarget::try_as_machine_ref) == Some(machine)).map(|volume| (&volume.id).into())
}

pub(crate) fn requires_writer(named: &Environment, instances: &[Instance], volumes: impl Iterator<Item = Address>) -> bool {
    named.backup.as_ref().is_some_and(|backup| backup.continuous.is_some() || backup.schedule.or(backup.sanitized).is_some()) && data::declared(instances, volumes).next().is_some()
}

pub(crate) fn requires_pruning(named: &Environment, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool { retaining(named, state).is_some_and(|(on, _)| on == machine) }

pub(crate) fn retaining<'kept>(named: &'kept Environment, state: &'kept Snapshot) -> Option<(&'kept Id<{ Kind::Machine }>, Vec<(&'kept backups::Backups, &'kept ArchiveDeletion)>)> {
    let former = state.former_policies(named);
    let on = match &named.backup {
        Some(backup) => backup.deletion.as_ref()?.on.as_ref()?,
        None => former.iter().find_map(|policy| policy.deletion.as_ref()?.on.as_ref()).filter(|on| named.machines.iter().any(|machine| machine.id == **on))?,
    };
    let stores = named.backup.iter().chain(former).filter(|policy| soonest(policy).is_some()).filter_map(|policy| Some((policy, policy.deletion.as_ref()?))).collect::<Vec<_>>();
    (!stores.is_empty()).then_some((on, stores))
}

fn soonest(policy: &backups::Backups) -> Option<BackupSchedule> {
    let expiring = policy.continuous.map(|Continuous { base_backups, keep, .. }| BackupSchedule { every: base_backups.every, keep: keep.into(), .. });
    chain!(policy.schedule, policy.sanitized, expiring).min_by_key(|schedule| schedule.every)
}

pub(crate) fn isolation(named: &Environment, placement: &Placement) -> Result<(), DeploymentError> {
    let target = named.backup.as_ref().and_then(|backup| backup.deletion.as_ref()?.on.as_ref());
    let conflicts = target.filter(|on| {
        let here = placement.resources.instances.iter().filter(|instance| instance.hosting.runs_on(on.name()));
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

pub(crate) fn service<'placed>(
    operator: &Operator<'_>,
    named: &Environment,
    instances: impl IntoIterator<Item = &'placed Instance, IntoIter: Clone>,
    volumes: impl IntoIterator<Item = Address>,
    state: &Snapshot,
) -> Result<Option<Service>, DeploymentError> {
    let lost = lost_machine::Awaited::of(state);
    let sources = data::sources(data::declared(instances, volumes)).into_keys().filter(|data| data.covered(state) && !lost.includes(data)).collect::<Vec<_>>();
    let policy = named.backup.as_ref().and_then(|backup| Some((backup, backup.schedule?)));
    policy
        .filter(|_| !sources.is_empty())
        .map(|(policy, schedule)| {
            let record = servers(sources.iter().filter_map(Data::instance), |instance| state.writer(instance))?;
            let credentials = Secret::from(&policy.store).supplied(&operator.accounts.credentials);
            let sources = sources.into_iter().map(|data| {
                let volume = data.volume(state).map(|volume| RecordedVolume::of(state, volume)).transpose()?;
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
            unit(operator, HostDuty::Backup, schedule, &scheduled)
        })
        .transpose()
}

pub(crate) async fn sanitized_service<'placed>(
    operator: &Operator<'_>,
    named: &Environment,
    instances: impl IntoIterator<Item = &'placed Instance>,
    state: &Snapshot,
) -> Result<Option<Service>, DeploymentError> {
    let lost = lost_machine::Awaited::of(state);
    let originals = sanitized::originals(operator.host, operator.document, named, instances).await?;
    let originals = originals.into_iter().filter(|(_, original)| original.data.covered(state) && !lost.includes(&original.data)).collect::<BTreeMap<_, _>>();
    let policy = named.backup.as_ref().and_then(|backup| Some((backup, backup.sanitized?)));
    policy
        .filter(|_| !originals.is_empty())
        .map(|(policy, schedule)| {
            let read = originals.values().filter(|original| original.data.owner().is_some()).filter_map(|original| original.data.instance());
            let record = servers(read, |instance| state.writer(instance))?;
            let scheduled = Scheduled {
                backend: operator.document.backend.clone(),
                environment: named.id.name().clone(),
                store: policy.store.clone(),
                lock: None,
                sources: Sources::Sanitized(originals),
                record,
                credentials: Secret::from(&policy.store).supplied(&operator.accounts.credentials),
            };
            unit(operator, HostDuty::BackupSanitized, schedule, &scheduled)
        })
        .transpose()
}

pub(super) fn servers<'data, 'state>(instances: impl IntoIterator<Item = &'data Name>, find: impl Fn(&Name) -> Result<MemberRecord<'state>, PlanError>) -> Result<Record, DeploymentError> {
    let servers = instances.into_iter().collect::<BTreeSet<_>>().into_iter().map(|instance| {
        let unissued = || PlanError::unissued(Segment::Instance(instance.clone()).into(), IssuedValue::Login);
        let stored = find(instance).map_err(|_| unissued())?;
        let engine = &stored.ownership()?.engine;
        let required: &[Generated] = match engine {
            Engine::Postgres(Some(Cluster { system: Some(_), .. })) | Engine::KeyValue(_) | Engine::ReverseProxy => &[Generated::Password],
            Engine::Postgres(_) => return Err(unissued().into()),
            Engine::ObjectStorage(_) => &[Generated::AccessKeyId, Generated::SecretAccessKey],
        };
        let secrets = required.iter().map(|&word| Ok((word, stored.secret(word)?.clone()))).collect::<Result<_, RecordError>>()?;
        let credentials = record::Credentials { administrator: stored.instance.credentials.administrator.clone(), ..record::Credentials::default() };
        let ports = ServiceEngine::from(engine).ports().iter().map(|&port| Ok((port, stored.port(port)?))).collect::<Result<_, RecordError>>()?;
        let server = record::Instance {
            secrets,
            credentials,
            ownership: stored.instance.ownership.clone(),
            members: BTreeMap::from([(Location::from(stored.machine), Member { ports, ..Member::default() })]),
            ..record::Instance::default()
        };
        Ok::<_, DeploymentError>((instance.clone().into(), server))
    });
    Ok(Record { instances: servers.collect::<Result<_, _>>()? })
}

pub(crate) fn deletion_service(operator: &Operator<'_>, named: &Environment, placement: &Placement, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
    let (instances, retaining) = (&placement.resources.instances, retaining(named, state).filter(|(on, _)| *on == machine));
    let scheduled = retaining.and_then(|(_, policies)| Some((policies.iter().filter_map(|(policy, _)| soonest(policy)).min_by_key(|schedule| schedule.every)?, policies)));
    let retention = scheduled.map(|(schedule, policies)| {
        isolation(named, placement)?;
        let stores = policies.into_iter().map(|(policy, deletion)| {
            let is_former = named.backup.as_ref() != Some(policy);
            let served = || archiving::archived(instances).filter(|_| !is_former).map(Instance::name).cloned().collect();
            RetainedStore {
                store: policy.store.clone(),
                credential: deletion.credential.clone(),
                credentials: Secret::for_store(&policy.store, Some(&deletion.credential)).supplied(&operator.accounts.credentials),
                is_former,
                kept: if is_former { pruning::scheduled(policy) } else { pruning::kept(operator.document, instances, named, state, &BTreeSet::new()) },
                servers: policy.continuous.map(|continuous| (continuous, served())),
            }
        });
        let retention = Retention { backend: operator.document.backend.clone(), environment: named.id.name().clone(), stores: stores.collect(), protected: pruning::protected(state) };
        unit(operator, HostDuty::BackupPrune, schedule, &retention)
    });
    retention.transpose()
}

fn unit(operator: &Operator<'_>, name: HostDuty, schedule: BackupSchedule, duty: &impl Duty) -> Result<Service, DeploymentError> {
    Ok(Service {
        trigger: Trigger::Schedule { schedule: Schedule { timing: Timing::Interval(schedule.every.0), within: schedule.limit().into() }, .. },
        after: [DOCKER.to_owned()].into(),
        stop: Stop { signal: None, within: Duration::from_secs(90) },
        ..duty.unit(unit_place(&operator.project, name), &engine_path(EngineHome::System))?
    })
}

// --- [RUNS]

fn answered<Done: Display, Failures: IntoIterator<Item = DeploymentError>>(
    environment: &Name,
    result: Result<Done, DeploymentError>,
    output: &mut Output<'_>,
    failures: impl FnOnce(Done) -> Failures,
) -> Result<(), DeploymentError> {
    let printed = result.and_then(|done| {
        let unprinted = output(&done).err();
        DeploymentError::all(unprinted.into_iter().chain(failures(done)))
    });
    printed.map_err(|error| error.within(Some(Surrounding::declared(environment))))
}

async fn archive(run: &Run, Scheduled { backend, environment, store, lock, sources, record, credentials }: Scheduled) -> Result<Backups, DeploymentError> {
    let (id, project) = (Uuid::now_v7(), &project(&backend, &environment));
    let connecting = async || {
        let docker = Host::socket(SYSTEM_SOCKET.as_ref()).answer(Ready::within().into()).await?;
        let accounts = accounts(credentials);
        let destination = repository_as(&backend, &environment, ArchiveFolder::Sanitized, &store, store.credential_scope(), &accounts).await?;
        Ok::<_, DeploymentError>((docker, repository(&backend, &environment, &store, &accounts).await?, destination))
    };
    let (docker, storage, destination) = &run.bounded(connecting).await?;
    let state = &Snapshot::from_storage(record, Volumes::default());
    let save = async |ArchiveSource { data, subject, volume }: &ArchiveSource| {
        let opened = data.open_recorded((docker, project, EngineHome::System), state, volume.as_ref(), NonZero::<usize>::MIN).await?;
        let Captured { at, contents, file } = opened.capture(|_| false, drop).await?;
        let capture = Capture { subject, id, captured: at, expiry: Expiry::Scheduled, description: &contents, file: file.path(), retain_until: lock.map(lock_end), .. };
        Ok(storage.save(capture).await?)
    };
    let saving = async {
        match &sources {
            Sources::Live(sources) => each(run, sources.iter().map(|source| (&source.data, &source.subject, source)), save).await,
            Sources::Sanitized(originals) => {
                let (registry, bound) = (Client::new(AuthConfig::default()), NonZero::<usize>::MIN);
                let place = Place { docker, project, registry: (&registry, None), state, originals: storage, bound };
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
    };
    let finishing = async {
        join(storage.finished(), destination.finished()).await;
    };
    run.settling(saving, finishing).await
}

async fn prune(run: &Run, Retention { backend, environment, stores, protected }: Retention) -> Result<pruning::Pruned, DeploymentError> {
    let place = (&backend, &environment);
    let opening = stream::iter(&stores).then(async |store| {
        let opened = run.bounded(async || store.expiring(place, &protected).await).await;
        DeploymentError::contained(opened).map(|opened| opened.map_err(|failure| failure.during(format!("prune {}", store.store))))
    });
    let (expiring, failures): (Vec<_>, Vec<_>) = opening.try_collect::<Vec<_>>().await?.into_iter().partition_result();
    let mut pruned = pruning::expire(run, &expiring.into_iter().flatten().collect::<Vec<_>>(), None, &async || Ok(())).await;
    pruned.failures.extend(failures);
    let expiring = stream::iter(&stores).then(async |store| match run.bounded(async || store.expiry(place).await).await {
        Ok(Some(expiry)) => expiry.expire(run, &async || Ok(())).await,
        Ok(None) => Vec::new(),
        Err(failure) => vec![Err(failure.during(format!("open the continuous archives in {}", store.store)))],
    });
    Ok(pruned.with_servers(expiring.flat_map(stream::iter).collect().await))
}
