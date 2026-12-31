use core::time::Duration;
use std::collections::BTreeSet;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::chain;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_service_manager::{ProcessState, supervision::Scope};

use super::services::RotatingServer;
use super::{OpenRotation, deployed};
use crate::DeploymentError;
use crate::host::{boxed, each};
use crate::machines::daemons::{UnitName, services_on};
use crate::operator::{Claimed, Operator};
use crate::services::access;
use crate::state::Snapshot;
use crate::state::invocations::Invocation;
use crate::state::replicas::Member;
use crate::state::work::duties::ArchiveFolder;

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl OpenRotation {
    pub(super) async fn pending(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<BTreeSet<PendingWork>, DeploymentError> {
        let is_in_service = |machine: &Id<{ Kind::Machine }>| !state.target(machine.name()).is_out_of_service();
        let holds_former = |member: &Member| member.on.try_as_machine_ref().is_none_or(is_in_service) && state.rotates_from(&member.credentials);
        let copies = state.processes().filter(|(_, replicas)| replicas.members.values().any(holds_former)).map(|(process, _)| PendingWork::Copies(process));
        let archived = state.rotating_servers().filter(|server| server.renews_administrator() && state.service_volumes(server.name).next().is_some());
        let machines = archived.flat_map(|server| server.hosts(operator.environment)).filter(|machine| operator.serves(machine, state)).collect::<BTreeSet<_>>();
        let reading = async || {
            let backups = each(machines, operator.run.parallel, async |machine| Ok::<_, DeploymentError>(operator.is_archiving(machine, state).await?.then(|| PendingWork::Backup(machine.clone()))));
            let runs = operator.pending_workloads(|Invocation { run, registration, .. }| {
                let is_there = run.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).is_none_or(is_in_service);
                (is_there && state.rotates_from(&registration.credentials)).then(|| PendingWork::Run { workload: run.workload.clone(), id: run.id })
            });
            Ok::<_, DeploymentError>((DeploymentError::collected::<_, Vec<_>>(backups.await)?, runs.await?))
        };
        let (backups, runs) = operator.run.bounded(reading).await?;
        Ok(chain!(runs, backups.into_iter().flatten(), copies).collect())
    }

    fn unmoved<'held>(&self, operator: &'held Operator<'_>, state: &'held Snapshot) -> impl Iterator<Item = (&'held Id<{ Kind::Machine }>, RotatingServer<'held>)> {
        let is_unmoved = move |host: &&Id<{ Kind::Machine }>| operator.serves(host, state) && !self.progress.moved.contains(*host);
        state.rotating_servers().flat_map(move |server| server.hosts(operator.environment).filter(is_unmoved).map(move |host| (host, server)))
    }

    pub(super) fn supervised<'held>(&self, operator: &'held Operator<'_>, state: &'held Snapshot) -> impl Iterator<Item = &'held Id<{ Kind::Machine }>> {
        self.unmoved(operator, state).filter(move |(_, server)| !state.is_stopped() && server.is_administered()).map(|(host, _)| host)
    }

    pub(super) async fn move_consumers(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        Box::pin(self.move_programs(claimed)).await?;
        let state = claimed.state();
        let moved = self.unmoved(claimed, &state).map(|(host, _)| host.clone()).collect::<Vec<_>>();
        let members = self.unmoved(claimed, &state).filter_map(|(host, server)| {
            let member = state.services.member(server.name, Some(host.name())).ok()?;
            state.member_volume(member).map(|_| (host, [member]))
        });
        let members = grouped::<_, _, Vec<_>>(members);
        let keeping = async || {
            let kept = each(members, claimed.run.parallel, async |(host, members)| {
                let docker = claimed.claim.fenced(claimed.docker(claimed.require(host)?, &state).await?);
                claimed.claim.admit().await?;
                for member in members {
                    access::keep(&docker, &state, member).await?;
                }
                Ok::<_, DeploymentError>(())
            });
            DeploymentError::collected::<_, ()>(kept.await)
        };
        claimed.run.bounded(keeping).await?;
        Self::revise(claimed.claim, |_, rotation| rotation.progress.moved.extend(moved)).await.map(drop)
    }
}

impl Operator<'_> {
    async fn is_archiving(&self, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<bool, DeploymentError> {
        let manager = services_on(self.client(self.require(machine)?, state).await?.into()).await?;
        let units = ArchiveFolder::VARIANTS.iter().map(|folder| UnitName::from(folder.duty()).id(&self.project, Scope::System));
        let statuses = stream::iter(units).then(async |unit| manager.status(&unit).await);
        Ok(statuses.try_any(async |status| status.is_some_and(|status| matches!(status.process, ProcessState::Running { .. }))).await?)
    }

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
            let waiting = boxed(|| self.converge_copies(&state, &processes)).await?.waiting()?;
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
}
