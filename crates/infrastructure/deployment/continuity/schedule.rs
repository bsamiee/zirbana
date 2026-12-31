use core::fmt::{self, Display};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use uuid::Uuid;
use zirbana::app::process::Ready;
use zirbana::backups::{BackupSchedule, Continuous};
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::Expiry;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Host, Project, ProjectClient};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_postgres::pgbackrest::BaseBackup;
use zirbana_registry::{Client, credentials::AuthConfig};
use zirbana_service_manager::supervision::{Period, Stop};
use zirbana_service_manager::{Schedule, Service, Timing, Trigger};

use super::pruning::Pruned;
use super::sources::{ArchiveSource, Archiver, Place};
use super::{ArchiveAccess, archiving, data, lost_machine};
use crate::errors::Surrounding;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{NAMESPACE, project};
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{DOCKER, engine_path};
use crate::machines::daemons::UnitName;
use crate::operator::Operator;
use crate::state::record::{self, Cluster, Engine, Location, Member, MemberRecord, Record};
use crate::state::volumes::Volumes;
use crate::state::work::duties::{ArchiveFolder, ArchiveSchedule, Assignment, StoreRetention};
use crate::state::{Snapshot, sealed};
use crate::{DeploymentError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

const REVIEWED_EVERY: Period = Period::from_mins(60).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    access: ArchiveAccess,
    work: Work,
    pub(crate) record: Record,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum Work {
    Archives { folder: ArchiveFolder, sources: Vec<ArchiveSource>, lock: Option<quantities::Duration> },
    BaseBackups(Continuous),
}

impl Duty for Scheduled {
    const NAME: &'static str = HostDuty::Backup.into_str();

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError> {
        let Self { access, work, record } = self;
        let (access, state) = (access.open(), &Snapshot::from_storage(record, Volumes::default()));
        let project = &project(&access.backend, &access.environment);
        let performing = async {
            let docker = &run.bounded(async || system_docker(project).await).await?;
            match work {
                Work::Archives { folder, sources, lock } => {
                    let opening = async || Ok::<_, DeploymentError>((access.folder(ArchiveFolder::Backups).await?, access.folder(folder).await?));
                    let (originals, repository) = run.bounded(opening).await?;
                    let (archiver, registry) = (&Archiver { id: Uuid::now_v7(), originals, repository, expiry: Expiry::Scheduled, lock }, Client::new(AuthConfig::default()));
                    let place = Place { docker, state, registry: (&registry, None) };
                    let making = archiver.each(run, &sources, async |source| {
                        let (captured, cleared) = Box::pin(source.capture(place, &archiver.originals)).await?;
                        Ok((archiver.save(&source.subject, &captured).await?, cleared))
                    });
                    answered(run.settling(making, archiver.repository.finished()).await?, output, |created| created.failures)
                }
                Work::BaseBackups(continuous) => {
                    let (taken, failures) = archiving::take_base_backups(run, docker, &access, &continuous, &state.services).await?;
                    let printed = fmt::from_fn(|out| taken.iter().try_for_each(|(instance, BaseBackup { label, kind, .. })| writeln!(out, "Took {kind} base backup {label} of {instance}")));
                    answered(printed, output, |_| failures)
                }
            }
        };
        performing.await.map_err(|error| error.within(Some(Surrounding::declared(&access.environment))))
    }
}

impl Duty for StoreRetention<ArchiveAccess> {
    const NAME: &'static str = HostDuty::BackupPrune.into_str();

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError> {
        let environment = self.policies.first().map(|policy| policy.store.environment.clone());
        let retention = self.try_map(async |access| Ok(access.open())).await?;
        let pruned = retention.expire(run, async || system_docker(&Project::helper(NAMESPACE)).await, None, &async || Ok(())).await;
        pruned.and_then(|pruned| answered(pruned, output, Pruned::failures)).map_err(|error| error.within(environment.as_ref().map(Surrounding::declared)))
    }
}

async fn system_docker(project: &Project) -> Result<ProjectClient, DeploymentError> {
    Ok(Host::socket(SYSTEM_SOCKET.as_ref()).answer(Ready::within().into()).await?.project(project, NonZero::<usize>::MIN))
}

fn answered<Done: Display, Failures: IntoIterator<Item = DeploymentError>>(done: Done, output: &mut Output<'_>, failures: impl FnOnce(Done) -> Failures) -> Result<(), DeploymentError> {
    let unprinted = output(&done).err();
    DeploymentError::all(unprinted.into_iter().chain(failures(done)))
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLACEMENT]

pub(crate) fn volumes<'placed>(placement: &'placed Placement, machine: &'placed Id<{ Kind::Machine }>) -> impl Iterator<Item = Address> + 'placed {
    let managed = placement.resources.instances.iter().filter_map(|instance| instance.volume.as_ref()).collect::<BTreeSet<_>>();
    let archived = placement.resources.volumes.iter().filter(move |volume| volume.shared_filesystem().is_none() && !managed.contains(&volume.id));
    archived.filter(move |volume| volume.on.machines().next() == Some(machine)).map(|volume| (&volume.id).into())
}

pub(crate) fn pruning_machine<'state>(named: &'state Environment, state: &'state Snapshot) -> Option<&'state Id<{ Kind::Machine }>> {
    match &named.backup {
        Some(backup) => backup.deletion.as_ref()?.on.as_ref(),
        None => {
            let machines = state.former_policies(named).into_iter().find_map(|policy| policy.deletion.as_ref()?.on.as_ref());
            machines.filter(|on| named.machines.iter().any(|machine| machine.id == **on))
        }
    }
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

// --- [ASSIGNMENTS]

impl<'run> Operator<'run> {
    async fn archived_on<'placed, P: ServicePlacement + 'placed>(
        &self,
        folder: ArchiveFolder,
        written: impl IntoIterator<Item = &'placed Instance<P>, IntoIter: Clone>,
        volumes: impl IntoIterator<Item = Address>,
        state: &Snapshot,
    ) -> Result<Vec<ArchiveSource>, DeploymentError> {
        let lost = lost_machine::Awaited::of(state);
        let found = self.sources(folder, written, volumes, state, None).await.whole()?;
        Ok(found.into_iter().filter(|source| !lost.includes(&source.data)).collect())
    }

    pub(crate) async fn archive_assignments(&self, placement: &Placement, state: &Snapshot, key: &SecretString) -> Result<Vec<(&'run Id<{ Kind::Machine }>, Assignment)>, DeploymentError> {
        let (named, instances) = (self.environment, &placement.resources.instances);
        let writing = named.backup.as_ref().map(async |policy| {
            let store = &self.archive_access(&policy.store, None).recorded(key).await?;
            if policy.sanitized.is_some() {
                self.archived_on(ArchiveFolder::Sanitized, instances.iter().filter(|instance| instance.hosting.engine().is_none()), [], state).await?;
            }
            let assigning = stream::iter(named.machines.iter().cartesian_product(ArchiveFolder::schedules(policy))).then(async |(Machine { id, .. }, (folder, schedule))| {
                let here = instances.iter().filter(|instance| instance.hosting.runs_on(id.name()));
                let continuous = policy.continuous.filter(|_| folder == ArchiveFolder::Continuous);
                let sources = if continuous.is_some() {
                    here.filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres)).map(|instance| (instance.address().to_string(), None)).collect::<BTreeMap<_, _>>()
                } else {
                    let found = self.archived_on(folder, here.filter(|instance| state.is_written_on(instance, id)), volumes(placement, id), state).await?;
                    let sealing = found.iter().map(|source| Ok((source.subject.to_string(), source.omission.as_ref().map(|_| sealed(key, source)).transpose()?)));
                    sealing.collect::<Result<_, serde_json::Error>>()?
                };
                let lock = policy.lock.filter(|_| folder == ArchiveFolder::Backups);
                let schedule = ArchiveSchedule { folder, sources, continuous, every: schedule.every, within: schedule.limit(), lock, store: store.clone() };
                Ok::<_, DeploymentError>((!schedule.sources.is_empty()).then_some((id, Assignment::Archive(schedule))))
            });
            assigning.try_filter_map(async |assigned| Ok(assigned)).try_collect::<Vec<_>>().await
        });
        let writing = OptionFuture::from(writing).await.transpose()?.unwrap_or_default();
        let on = named.machines.iter().map(|machine| &machine.id).find(|id| pruning_machine(named, state) == Some(*id));
        let retention = OptionFuture::from(on.map(|_| self.recorded_retention(instances, state, key))).await.transpose()?.flatten();
        Ok(writing.into_iter().chain(on.zip(retention.map(Assignment::Prune))).collect())
    }
}

// --- [SERVICES]

impl Operator<'_> {
    pub(crate) fn has_archive_services(&self, placement: &Placement, instances: &[Instance], machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> bool {
        let is_writing =
            || self.environment.backup.as_ref().is_some_and(|policy| ArchiveFolder::schedules(policy).next().is_some()) && data::declared(instances, volumes(placement, machine)).next().is_some();
        pruning_machine(self.environment, state) == Some(machine) || is_writing()
    }

    pub(crate) async fn archive_services(
        &self,
        placement: &Placement,
        instances: &[Instance],
        machine: &Id<{ Kind::Machine }>,
        state: &Snapshot,
    ) -> impl Iterator<Item = (HostDuty, Result<Option<Service>, DeploymentError>)> + use<> {
        let is_written = |instance: &&Instance| placement.resources.instances.iter().any(|placed| placed.name() == instance.name() && state.is_written_on(placed, machine));
        let member = |instance: &Name| state.services.member(instance, Some(machine.name()));
        let archiving = async |folder: ArchiveFolder| -> Result<Option<Service>, DeploymentError> {
            let Some((policy, schedule)) = self.environment.backup.as_ref().and_then(|policy| Some((policy, folder.schedule(policy)?))) else { return Ok(None) };
            let (work, every, is_idle, read): (Work, Period, bool, BTreeSet<Name>) = match policy.continuous.filter(|_| folder == ArchiveFolder::Continuous) {
                Some(continuous) => {
                    let is_started = |instance: &&Name| member(instance).is_ok_and(|server| server.instance.cluster().is_some_and(|cluster| cluster.system.is_some()));
                    let started = archiving::archived(instances).map(Instance::name).filter(is_started).cloned().collect::<BTreeSet<_>>();
                    (Work::BaseBackups(continuous), schedule.every.0.min(REVIEWED_EVERY), started.is_empty(), started)
                }
                None => {
                    let found = self.archived_on(folder, instances.iter().filter(is_written), volumes(placement, machine), state).await?;
                    let read = found.iter().filter(|source| source.reads_server()).filter_map(|source| source.data.instance().cloned()).collect();
                    let sources = found.into_iter().map(|source| source.scheduled(state)).collect::<Result<Vec<_>, _>>()?;
                    let (is_idle, lock) = (sources.is_empty(), policy.lock.filter(|_| folder == ArchiveFolder::Backups));
                    (Work::Archives { folder, sources, lock }, schedule.every.0, is_idle, read)
                }
            };
            if is_idle {
                return Ok(None);
            }
            let scheduled = Scheduled { access: self.archive_access(&policy.store, None).supplied().await?, work, record: servers(&read, member)? };
            self.unit(folder.duty(), every, schedule, &scheduled).map(Some)
        };
        let archiving = ArchiveFolder::VARIANTS.iter().map(async |&folder| (folder.duty(), archiving(folder).await));
        let (archiving, pruning) = tokio::join!(join_all(archiving), self.pruning_service(placement, machine, state));
        archiving.into_iter().chain([(HostDuty::BackupPrune, pruning)])
    }

    async fn pruning_service(&self, placement: &Placement, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
        if pruning_machine(self.environment, state) != Some(machine) {
            return Ok(None);
        }
        let retention = self.unattended_retention(&placement.resources.instances, state)?;
        let soonest = retention.as_ref().and_then(|retention| retention.policies.iter().map(|policy| policy.schedule).min_by_key(|schedule| schedule.every));
        let Some((retention, schedule)) = retention.zip(soonest) else { return Ok(None) };
        isolation(self.environment, placement)?;
        self.unit(HostDuty::BackupPrune, schedule.every.0, schedule, &retention.try_map(ArchiveAccess::supplied).await?).map(Some)
    }

    fn unit(&self, name: HostDuty, every: Period, schedule: BackupSchedule, duty: &impl Duty) -> Result<Service, DeploymentError> {
        Ok(Service {
            trigger: Trigger::Schedule { schedule: Schedule { timing: Timing::Interval(every), within: schedule.limit().into() }, .. },
            after: [DOCKER.to_owned()].into(),
            stop: Stop { signal: None, within: Duration::from_secs(90) },
            ..duty.unit(UnitName::from(name).place(&self.project), &engine_path(EngineHome::System))?
        })
    }
}

fn servers<'state>(instances: &BTreeSet<Name>, find: impl Fn(&Name) -> Result<MemberRecord<'state>, PlanError>) -> Result<Record, DeploymentError> {
    let servers = instances.iter().map(|instance| {
        let unissued = || PlanError::unissued(Segment::Instance(instance.clone()).into(), IssuedValue::Login);
        let stored = find(instance).map_err(|_| unissued())?;
        let engine = &stored.ownership()?.engine;
        let required: &[Generated] = match engine {
            Engine::Postgres(Some(Cluster { system: Some(_), .. })) | Engine::KeyValue(_) | Engine::ReverseProxy => &[Generated::Password],
            Engine::Postgres(_) => return Err(unissued().into()),
            Engine::ObjectStorage(_) => &[],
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
