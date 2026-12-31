use core::fmt::{self, Display};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana::app::process::Ready;
use zirbana::backups::{BackupSchedule, Continuous};
use zirbana::daemon::HostDuty;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::Expiry;
use zirbana_docker::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Host, Project, ProjectClient};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_postgres::pgbackrest::BaseBackup;
use zirbana_service_manager::supervision::{Period, Stop};
use zirbana_service_manager::{Schedule, Service, Timing, Trigger};

use super::pruning::{Admission, Pruned};
use super::sources::ArchiveSource;
use super::{ArchiveAccess, archiving, data};
use crate::DeploymentError;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{NAMESPACE, project};
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{DOCKER, engine_path};
use crate::machines::daemons::UnitName;
use crate::operator::Operator;
use crate::state::record::{Engine, MemberRecord, Record};
use crate::state::work::continuity::Data;
use crate::state::work::duties::{ArchiveFolder, ArchiveSchedule, Assignment, StoreRetention};
use crate::state::{Snapshot, sealed};

// --- [VALUES] --------------------------------------------------------------------------

const REVIEWED_EVERY: Period = Period::from_mins(60).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
pub(crate) struct Scheduled {
    access: ArchiveAccess,
    folder: ArchiveFolder,
    sources: Vec<ArchiveSource>,
    lock: Option<quantities::Duration>,
    continuous: Option<Continuous>,
    pub(crate) record: Record,
}

impl Duty for Scheduled {
    const NAME: &'static str = HostDuty::Backup.into_str();

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError> {
        let Self { access, folder, sources, lock, continuous, record } = self;
        let (access, state) = (access.open(), &Snapshot::from_storage(record));
        let project = &project(&access.backend, &access.environment);
        let performing = async {
            let docker = &run.bounded(async || system_docker(project).await).await?;
            if let Some(continuous) = continuous {
                let (taken, failures) = archiving::take_base_backups(run, docker, &access, &continuous, &state.services).await?;
                let printed = fmt::from_fn(|out| taken.iter().try_for_each(|(instance, BaseBackup { label, kind, .. })| writeln!(out, "Took {kind} base backup {label} of {instance}")));
                return answered(printed, output, |_| failures);
            }
            let making = access.with_archiver(run, folder, Expiry::Scheduled, lock, async |archiver| {
                let capturing = async |source: &ArchiveSource| Box::pin(source.capture(docker, state, &archiver.originals)).await;
                archiver.each(run, &sources, capturing).await
            });
            answered(making.await?, output, |created| created.failures)
        };
        performing.await.map_err(|error| error.within(Some(&access.environment)))
    }
}

impl Duty for StoreRetention<ArchiveAccess> {
    const NAME: &'static str = HostDuty::BackupPrune.into_str();

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError> {
        let environment = self.policies.first().map(|policy| policy.store.environment.clone());
        let retention = self.try_map(async |access| Ok(access.open())).await?;
        let pruned = retention.prune(run, async || system_docker(&Project::helper(NAMESPACE)).await, None, Admission::Unattended).await;
        pruned.and_then(|pruned| answered(pruned, output, Pruned::failures)).map_err(|error| error.within(environment.as_ref()))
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
            machines.filter(|on| named.machines.find(*on).is_some())
        }
    }
}

pub(crate) fn isolation(named: &Environment, placement: &Placement) -> Result<(), DeploymentError> {
    let target = named.backup.as_ref().and_then(|backup| backup.deletion.as_ref()?.on.as_ref());
    let conflicts = target.filter(|on| {
        let here = placement.servers_on(on.name());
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
        machine: &Id<{ Kind::Machine }>,
        instances: impl IntoIterator<Item = &'placed Instance<P>, IntoIter: Clone>,
        placement: &Placement,
        state: &Snapshot,
    ) -> Result<Vec<ArchiveSource>, DeploymentError> {
        let is_written = |instance: &&Instance<P>| {
            folder == ArchiveFolder::Continuous || placement.resources.instances.iter().any(|placed| placed.name() == instance.name() && state.is_written_on(placed, machine))
        };
        self.sources(folder, instances.into_iter().filter(is_written), volumes(placement, machine), state, None).await.whole()
    }

    pub(crate) async fn archive_assignments(&self, placement: &Placement, state: &Snapshot, key: &SecretString) -> Result<Vec<(&'run Id<{ Kind::Machine }>, Assignment)>, DeploymentError> {
        let (named, instances) = (self.environment, &placement.resources.instances);
        let writing = named.backup.as_ref().map(async |policy| {
            let store = &self.archive_access(&policy.store, None).recorded(key).await?;
            if policy.sanitized.is_some() {
                self.sources(ArchiveFolder::Sanitized, instances.iter().filter(|instance| instance.hosting.engine().is_none()), [], state, None).await.whole()?;
            }
            let assigning = stream::iter(named.machines.iter().cartesian_product(ArchiveFolder::schedules(policy))).then(async |(Machine { id, .. }, (folder, schedule))| {
                let here = instances.iter().filter(|instance| instance.hosting.runs_on(id.name()));
                let continuous = policy.continuous.filter(|_| folder == ArchiveFolder::Continuous);
                let found = self.archived_on(folder, id, here, placement, state).await?;
                let sealing = found.iter().map(|source| Ok((source.subject.to_string(), source.omission.as_ref().map(|_| sealed(key, source)).transpose()?)));
                let sources = sealing.collect::<Result<BTreeMap<_, _>, serde_json::Error>>()?;
                let schedule = ArchiveSchedule { folder, sources, continuous, every: schedule.every, within: schedule.limit(), lock: folder.lock(policy), store: store.clone() };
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
        let member = |instance: &Name| state.services.member(instance, Some(machine.name()));
        let archiving = async |folder: ArchiveFolder| -> Result<Option<Service>, DeploymentError> {
            let Some((policy, schedule)) = self.environment.backup.as_ref().and_then(|policy| Some((policy, folder.schedule(policy)?))) else { return Ok(None) };
            let continuous = policy.continuous.filter(|_| folder == ArchiveFolder::Continuous);
            let is_started = |source: &ArchiveSource| match &source.data {
                Data::Server(instance) => member(instance).is_ok_and(|server| server.instance.cluster().is_some_and(|cluster| cluster.system.is_some())),
                Data::Database(_) | Data::KeyValue(_) | Data::Keys { .. } | Data::Bucket { .. } | Data::Volume(_) => true,
            };
            let found = self.archived_on(folder, machine, instances, placement, state).await?.into_iter().filter(is_started).collect::<Vec<_>>();
            if found.is_empty() {
                return Ok(None);
            }
            let every = continuous.map_or(schedule.every.0, |_| schedule.every.0.min(REVIEWED_EVERY));
            let read = found.iter().filter(|source| source.reads_server()).filter_map(|source| source.data.instance().cloned()).collect();
            let sources = found.into_iter().map(|source| source.scheduled(state)).collect::<Result<_, _>>()?;
            let (access, lock) = (self.archive_access(&policy.store, None).supplied().await?, folder.lock(policy));
            let scheduled = Scheduled { access, folder, sources, lock, continuous, record: servers(&read, member)? };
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
        let has_data = !matches!(engine, Engine::Postgres(_)) || stored.instance.cluster().is_some_and(|cluster| cluster.system.is_some());
        (has_data && stored.instance.is_initialized(engine)).ok_or_else(unissued)?;
        ServiceEngine::from(engine).ports().iter().try_for_each(|&port| stored.port(port).map(drop))?;
        Ok::<_, DeploymentError>((instance.clone().into(), stored.administered()))
    });
    Ok(Record { instances: servers.collect::<Result<_, _>>()? })
}
