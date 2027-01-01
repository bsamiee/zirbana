use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::chain;
use strum::VariantArray;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_provisioning::graph::{Action, Interruption, waiting};
use zirbana_rollouts::copies::Versions;
use zirbana_service_manager::{ProcessState, supervision::Scope};

use super::services::RotatingServer;
use super::{OpenRotation, permit};
use crate::DeploymentError;
use crate::errors::failure::report;
use crate::errors::refused;
use crate::host::{boxed, each};
use crate::machines::daemons::{UnitName, services_on};
use crate::operator::{Claimed, Operator};
use crate::plan::{Extent, Proposal, Review, report};
use crate::releases::rollouts::OpenRollout;
use crate::services::access;
use crate::state::Snapshot;
use crate::state::invocations::Invocation;
use crate::state::replicas::Member;
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[report(Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, strum::EnumTryAs)]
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
    // --- [RELEASES]

    pub(super) fn rolling(&self, state: &Snapshot) -> impl Iterator<Item = (Address, String)> {
        rolling(state, |app| {
            let (_, Versions { candidate, stable }) = state.versions(app);
            self.work.programs.contains(&Address::from(app)) && candidate.map(|version| version.contents.identity) != stable.map(|version| version.contents.identity)
        })
    }

    pub(super) async fn release<T>(&self, operator: &Operator<'_>, state: &Snapshot, work: impl AsyncFnOnce(Proposal<'_>) -> Result<T, DeploymentError>) -> Result<Option<T>, DeploymentError> {
        let hosts = self.supervised(operator, state).map(|host| Address::from(StepKind::Daemons(host.name())));
        let roots = hosts.chain(self.work.programs.iter().cloned()).collect::<BTreeSet<_>>();
        if roots.is_empty() {
            return Ok(None);
        }
        let intended = operator.restored(state)?;
        work(operator.plan(&intended, Review { extent: Extent::Rotation(&roots, state), .. }).await?).await.map(Some)
    }

    async fn move_programs(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        let state = claimed.state();
        let outstanding = |state: &Snapshot| {
            let outstanding = self.work.programs.iter().filter_map(|program| {
                let released = if program.kind() == Kind::App { program.child(Segment::Release) } else { program.clone() };
                match state.work(&released) {
                    None => Some((released, "its credential change has no recorded release")),
                    Some(work) => state.rotates_from(work.requirements().credentials).then_some((released, "its recorded workload still needs the replacement credential")),
                }
            });
            permit(outstanding)
        };
        if state.releases.pending().is_none() && self.supervised(claimed, &state).next().is_none() && outstanding(&state).is_ok() {
            return Ok(());
        }
        permit(self.rolling(&state))?;
        let releasing = self.release(claimed, &state, async |proposal: Proposal<'_>| {
            permit(refusals(&proposal.plan, claimed.environment, |address| self.progress.interrupted.contains(address)))?;
            proposal.apply_claimed(claimed).await
        });
        let Some(applied) = Box::pin(releasing).await? else { return Ok(()) };
        let withheld = applied.outcome.withheld().map(|(address, needs)| refused(address, waiting(needs))).collect::<Vec<_>>();
        DeploymentError::all(applied.outcome.into_errors().chain(withheld))?;
        outstanding(&claimed.state())
    }

    // --- [CONSUMERS]

    pub(super) async fn pending(&self, operator: &Operator<'_>, state: &Snapshot) -> Result<BTreeSet<PendingWork>, DeploymentError> {
        let is_in_service = |machine: &Id<{ Kind::Machine }>| !state.target(machine.name()).is_out_of_service();
        let holds_former = |member: &Member| member.on.try_as_machine_ref().is_none_or(is_in_service) && state.rotates_from(&member.credentials);
        let copies = state.processes().filter(|(_, replicas)| replicas.members.values().any(holds_former)).map(|(process, _)| PendingWork::Copies(process));
        let archived = state.rotating_servers().filter(|server| server.renews_administrator() && state.service_volumes(server.name).next().is_some());
        let machines = archived.flat_map(|server| server.hosts(operator.environment)).filter(|machine| operator.serves(machine, state)).collect::<BTreeSet<_>>();
        let reading = async || {
            let backups = each(machines, operator.run.parallel, async |machine| {
                let manager = services_on(operator.client(operator.require(machine)?, state).await?.into()).await?;
                let units = ArchiveFolder::VARIANTS.iter().map(|folder| UnitName::from(folder.duty()).id(&operator.project, Scope::System));
                let statuses = stream::iter(units).then(async |unit| manager.status(&unit).await);
                let is_archiving = statuses.try_any(async |status| status.is_some_and(|status| matches!(status.process, ProcessState::Running { .. }))).await?;
                Ok::<_, DeploymentError>(is_archiving.then(|| PendingWork::Backup(machine.clone())))
            });
            let runs = operator.pending_workloads(|Invocation { run, registration, .. }| {
                let is_there = run.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).is_none_or(is_in_service);
                (is_there && state.rotates_from(&registration.credentials)).then(|| PendingWork::Run { workload: run.workload.clone(), id: run.id })
            });
            let backups = DeploymentError::collected::<_, Vec<_>>(backups.await)?.into_iter().flatten();
            Ok::<_, DeploymentError>(chain!(runs.await?, backups, copies).collect())
        };
        operator.run.bounded(reading).await
    }

    pub(super) fn supervised<'held>(&self, operator: &'held Operator<'_>, state: &'held Snapshot) -> impl Iterator<Item = &'held Id<{ Kind::Machine }>> {
        self.unmoved(operator, state).filter(move |(_, server)| !state.is_stopped() && (server.hosted().is_some() || server.renews_administrator())).map(|(host, _)| host)
    }

    pub(super) async fn move_consumers(&self, claimed: &Claimed<'_>) -> Result<(), DeploymentError> {
        Box::pin(self.move_programs(claimed)).await?;
        let state = claimed.state();
        let moved = self.unmoved(claimed, &state).map(|(host, _)| host.clone()).collect::<Vec<_>>();
        let members = self.unmoved(claimed, &state).filter_map(|(host, server)| {
            let member = state.services.member(server.name, Some(host.name())).ok()?;
            state.member_volume(member).map(|_| (host, member))
        });
        let keeping = async || {
            let kept = each(members, claimed.run.parallel, async |(host, member)| {
                let docker = claimed.claim.fenced(claimed.docker(claimed.require(host)?, &state).await?);
                claimed.claim.admit().await?;
                access::keep(&docker, &state, member).await
            });
            DeploymentError::collected::<_, ()>(kept.await)
        };
        claimed.run.bounded(keeping).await?;
        Self::revise(claimed.claim, |_, rotation| rotation.progress.moved.extend(moved)).await.map(drop)
    }

    fn unmoved<'held>(&self, operator: &'held Operator<'_>, state: &'held Snapshot) -> impl Iterator<Item = (&'held Id<{ Kind::Machine }>, RotatingServer<'held>)> {
        let is_unmoved = move |host: &&Id<{ Kind::Machine }>| operator.serves(host, state) && !self.progress.moved.contains(*host);
        state.rotating_servers().flat_map(move |server| server.hosts(operator.environment).filter(is_unmoved).map(move |host| (host, server)))
    }
}

impl Operator<'_> {
    pub(super) async fn await_pending(&self) -> Result<(), DeploymentError> {
        const LOOK: Duration = Duration::from_secs(5);
        let mut told = BTreeSet::new();
        loop {
            let state = self.state().await?;
            let Some(rotation) = OpenRotation::recorded(&state) else { return Ok(()) };
            let pending = rotation.pending(&self.with_environment(state.declared.as_deref().unwrap_or(self.environment)), &state).await?;
            if pending.is_empty() {
                return Ok(());
            }
            for work in &pending {
                if let PendingWork::Run { workload, id } = work {
                    self.run.bounded(async || self.advance_workload(workload, *id).await).await?;
                }
            }
            let copies = pending.iter().filter_map(PendingWork::try_as_copies_ref).cloned().collect::<BTreeSet<_>>();
            let waiting = boxed(|| self.converge_copies(&state, &copies)).await?.waiting()?;
            let reason = |work: &PendingWork| work.try_as_copies_ref().and_then(|process| Some(format!("{process} {}", waiting.get(process)?)));
            let reasons = pending.iter().map(|work| reason(work).unwrap_or_else(|| work.to_string())).collect::<BTreeSet<_>>();
            reasons.difference(&told).for_each(|reason| tracing::info!("{reason}, and no login ends before that"));
            told = reasons;
            self.run.pause(LOOK).await?;
        }
    }
}

pub(super) fn rolling(state: &Snapshot, concerns: impl Fn(&Id<{ Kind::App }>) -> bool) -> impl Iterator<Item = (Address, String)> {
    let advice = "Let it complete, pass its step with `release continue`, or take it back with `release abort`, and rotate again";
    let concerned = state.rollouts().filter(move |(app, ..)| concerns(app));
    concerned.map(move |(app, request, stage)| (Address::from(&app), format!("still changes its version, and new logins would send it back: {}. {advice}", OpenRollout::new(request, stage))))
}

pub(super) fn refusals(report: &report::Plan, named: &Environment, may_stop: impl Fn(&Address) -> bool) -> BTreeMap<Address, String> {
    let is_kept = |address: &Address| named.containers.find(address).is_some_and(|container| container.keep_running);
    let is_server = |address: &Address| matches!(StepKind::of(address), Some(StepKind::Runtime(_) | StepKind::ServerRuntime(_)));
    let servers = report.changes.iter().flat_map(|graph| graph.changes()).filter(|change| is_server(&change.address) && matches!(change.action, Action::Create | Action::Replace | Action::Remove));
    let servers = servers.map(|change| (&change.address, "a rotation never replaces the containers of a server"));
    let stopping = programs(report).filter(|(_, interruption)| *interruption == Interruption::Service);
    let stopping = stopping.filter_map(|(address, _)| match (is_kept(address), may_stop(address)) {
        (true, _) => Some((address, "keepRunning requires the running container to stay available, but its replacement needs the same exclusive resources")),
        (false, false) => Some((address, "it has to stop while it gets the new login. Allow that with `--interrupt`")),
        (false, true) => None,
    });
    servers.chain(stopping).map(|(address, reason)| (address.clone(), reason.to_owned())).collect()
}

pub(super) fn programs(report: &report::Plan) -> impl Iterator<Item = (&Address, Interruption)> {
    let changes = report.changes.iter().flat_map(|graph| graph.changes()).map(|change| (&change.address, change.interruption));
    changes.filter(|(address, _)| matches!(StepKind::of(address), Some(StepKind::Process(..) | StepKind::Container(_) | StepKind::Daemon(_))))
}
