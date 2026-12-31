use core::time::Duration;
use std::collections::BTreeSet;
use std::path::PathBuf;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, chain};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_service_manager::{Control, FileState, ProcessState, ServiceId, ServiceManager, supervision::Scope};
use zirbana_ssh::Client;

use super::{OpenRotation, deployed};
use crate::DeploymentError;
use crate::application::copies::Converged;
use crate::continuity::schedule::Scheduled;
use crate::errors::refused;
use crate::host::duty::Duty;
use crate::host::{boxed, each};
use crate::machines::daemons::{UnitName, service_prefix, services_on};
use crate::observation::service::Settings;
use crate::operator::{Claimed, Operator};
use crate::services::access;
use crate::services::postgres::queues::relays::Relay;
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::state::replicas::Member;
use crate::state::work::rotation::Service;

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum PendingWork {
    #[display("{workload} still has run {id}")]
    Run { workload: Address, id: Uuid },
    #[display("{_0} is taking a backup")]
    Backup(Id<{ Kind::Machine }>),
    #[display("{_0} has copies that finish the work they have")]
    Copies(ProcessReference),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Consumer {
    Archive,
    Relay,
    Monitor,
}

impl Consumer {
    const fn of(duty: HostDuty) -> Option<Self> {
        match duty {
            HostDuty::Backup | HostDuty::BackupSanitized | HostDuty::BaseBackup => Some(Self::Archive),
            HostDuty::OutboxRelay => Some(Self::Relay),
            HostDuty::Monitor => Some(Self::Monitor),
            HostDuty::BackupPrune | HostDuty::Supervisor | HostDuty::Workloads => None,
        }
    }
}

struct Consumers {
    manager: ServiceManager,
    units: Vec<(Consumer, (ServiceId, PathBuf))>,
}

impl Consumers {
    async fn installed(operator: &Operator<'_>, client: Client) -> Result<Self, DeploymentError> {
        let manager = services_on(client.into()).await?;
        let installed = manager.installed(&service_prefix(&operator.project), Scope::System).await?;
        let duties = installed.iter().filter_map(|installed| match UnitName::read(&operator.project, &installed.service.name)? {
            UnitName::Duty(duty) => Some(duty),
            UnitName::Daemon(_) | UnitName::Member(_) | UnitName::Router(_) => None,
        });
        let units = duties.sorted().filter_map(|duty| Some((Consumer::of(duty)?, UnitName::from(duty).place(&operator.project)))).collect();
        Ok(Self { manager, units })
    }

    async fn is_archiving(&self) -> Result<bool, DeploymentError> {
        let archives = self.units.iter().filter(|(consumer, _)| *consumer == Consumer::Archive).map(|(_, (unit, _))| unit);
        let statuses = stream::iter(archives).then(async |unit| self.manager.status(unit).await);
        Ok(statuses.try_any(async |status| status.as_ref().is_some_and(|unit| matches!(unit.process, ProcessState::Running { .. }))).await?)
    }

    async fn renew(&self, host: &Id<{ Kind::Machine }>, instances: &BTreeSet<&Name>, record: &Record) -> Result<(), DeploymentError> {
        for (consumer, place) in &self.units {
            let replaced = match consumer {
                Consumer::Archive => self.replace_settings(place, |mut archive: Scheduled| archive.record.replace_administrators(instances, record).then_some(archive)).await?,
                Consumer::Relay => self.replace_settings(place, |relay: Relay| relay.replace_credentials(instances, record)).await?,
                Consumer::Monitor => self.replace_settings(place, |settings: Settings| settings.replace_credentials(instances, record)).await?,
            };
            match (replaced, consumer) {
                (FileState::Absent, _) => return Err(refused(&Address::from(host), format!("cannot move the credentials of installed service {} without its settings", place.0))),
                (FileState::Outdated, Consumer::Relay | Consumer::Monitor) => self.manager.control(&place.0, Control::Restart).await?,
                (FileState::Outdated, Consumer::Archive) | (FileState::Current, _) => (),
            }
        }
        Ok(())
    }

    async fn replace_settings<D: Duty>(&self, (unit, path): &(ServiceId, PathBuf), change: impl FnOnce(D) -> Option<D>) -> Result<FileState, DeploymentError> {
        self.manager.replace_file(unit, path, |held| Ok::<_, DeploymentError>(change(read(held)?).map(|next| serde_json::to_vec(&next)).transpose()?)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OpenRotation {
    pub(super) async fn pending(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<BTreeSet<PendingWork>, DeploymentError> {
        let is_in_service = |machine: &Id<{ Kind::Machine }>| state.out_of_service(machine.name()).is_none();
        let holds_former = |member: &Member| member.on.try_as_machine_ref().is_none_or(is_in_service) && self.is_former(&member.credentials, state);
        let leaving = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(holds_former));
        let copies = leaving.filter_map(|(process, _)| ProcessReference::try_from(process).ok()).map(PendingWork::Copies);
        let archived = self.credentials.services.iter().filter(|service| service.administrator.is_some() && state.service_volumes(&service.instance).next().is_some());
        let machines = archived.flat_map(|service| service.hosts(state)).filter(|machine| is_in_service(machine)).collect::<BTreeSet<_>>();
        let reading = async || {
            let backups = each(machines, operator.run.parallel, async |machine| {
                let is_archiving = operator.consumers_on(state, machine).await?.is_archiving().await?;
                Ok::<_, DeploymentError>(is_archiving.then(|| PendingWork::Backup(machine.clone())))
            });
            let runs = operator.pending_workloads(|run, credentials| {
                let is_there = run.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).is_none_or(is_in_service);
                (is_there && self.is_former(credentials, state)).then(|| PendingWork::Run { workload: run.workload.clone(), id: run.id })
            });
            Ok::<_, DeploymentError>((DeploymentError::collected(backups.await)?, runs.await?))
        };
        let (backups, runs) = operator.run.bounded(reading).await?;
        Ok(chain!(runs, backups.into_iter().flatten(), copies).collect())
    }

    pub(super) async fn move_consumers(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let state = claimed.state();
        let is_waiting = |host: &&Id<{ Kind::Machine }>| state.out_of_service(host.name()).is_none() && !self.progress.moved.contains(*host) && claimed.find(*host).is_some();
        let hosts = self.credentials.services.iter().flat_map(|service| service.hosts(&state).filter(is_waiting).map(move |host| (host, service))).into_group_map();
        let moving = async || {
            let moving = each(hosts, claimed.run.parallel, async |(host, services)| claimed.move_consumers_of(&state, host, &services).await.map(|()| host.clone()));
            Ok::<_, DeploymentError>(moving.await)
        };
        let (moved, failures): (Vec<_>, Vec<_>) = claimed.run.bounded(moving).await?.into_iter().partition_result();
        Self::revise(claimed.claim, |rotation| rotation.progress.moved.extend(moved)).await?;
        DeploymentError::all(failures)
    }
}

impl Operator<'_> {
    pub(super) async fn await_pending(&self) -> Result<(), DeploymentError> {
        let mut told = BTreeSet::new();
        loop {
            let state = self.state().await?;
            let deployed = deployed(self, &state);
            let Some(rotation) = OpenRotation::recorded(&state) else { return Ok(()) };
            let pending = rotation.pending(&self.with_document(&deployed)?, &state).await?;
            if pending.is_empty() {
                return Ok(());
            }
            let mut processes = BTreeSet::new();
            for work in &pending {
                match work {
                    PendingWork::Run { workload, id } => self.run.bounded(async || self.advance_workload(workload, *id).await).await?,
                    PendingWork::Copies(process) => _ = processes.insert(process.clone()),
                    PendingWork::Backup(_) => (),
                }
            }
            let Converged { waiting, failures, .. } = boxed(|| self.converge_copies(&state, &processes)).await?;
            DeploymentError::all(failures)?;
            let reasons = pending.iter().map(|work| match work {
                PendingWork::Copies(process) if let Some(waiting) = waiting.get(process) => format!("{process} {waiting}"),
                PendingWork::Run { .. } | PendingWork::Backup(_) | PendingWork::Copies(_) => work.to_string(),
            });
            let reasons = reasons.collect::<BTreeSet<_>>();
            reasons.difference(&told).for_each(|reason| tracing::info!("{reason}, and no login ends before that"));
            told = reasons;
            self.run.pause(LOOK).await?;
        }
    }

    async fn consumers_on(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<Consumers, DeploymentError> {
        Consumers::installed(self, self.client(self.require(machine)?, state).await?).await
    }
}

impl Claimed<'_> {
    async fn move_consumers_of(&self, state: &Snapshot, host: &Id<{ Kind::Machine }>, services: &[&Service]) -> Result<(), DeploymentError> {
        let client = self.client(self.require(host)?, state).await?;
        self.claim.admit().await?;
        let instances = services.iter().filter(|service| service.is_administered()).map(|service| &*service.instance).collect::<BTreeSet<_>>();
        if !instances.is_empty() {
            Consumers::installed(self, client.clone()).await?.renew(host, &instances, &state.services).await?;
        }
        let docker = self.claim.fenced(self.engine(&client)?);
        for server in services.iter().filter_map(|service| state.services.member(&service.instance, Some(host.name())).ok()) {
            if let Some(volume) = state.member_volume(server) {
                access::keep(&docker, state, server, volume.name()).await?;
            }
        }
        Ok(())
    }
}
