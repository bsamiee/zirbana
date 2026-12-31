use core::fmt::Display;
use core::ops::Deref;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana::machine::upkeep::AutomaticRecovery;
use zirbana::machine::{Capacity, Machine, StorageDisposition};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{ObjectReference, SyncStatus};
use zirbana_compute::fencing::Ending;
use zirbana_compute::machines::{self, Change, Power};
use zirbana_maintenance::Boot;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Obstacle, Until};
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::ServiceId;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{Shutdown, Units};
use zirbana_state::StateFailure;

use super::replacements::{UNORDERED, require_replaceable};
use super::{PAUSE, PROGRESS, is_overdue, limit, resizes};
use crate::DeploymentError;
use crate::continuity::refused;
use crate::host::boxed;
use crate::machines::fencing::FenceError;
use crate::machines::servers::{self, is_ordered};
use crate::operator::Claimed;
use crate::releases::{Outcome, Unfinished};
use crate::state::Snapshot;
use crate::state::availability::{Condition, Evidence, Fenced, Vacancy, guards_itself};
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::lifecycle::{Compensation, MachineAddition, MachineChange, MachineLoss, MachineOperation, MachineStage, Successor};
use crate::state::work::machines::MachineOrder;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RECHECK: Duration = Duration::from_mins(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Lifecycle<'run> {
    pub(super) claimed: Claimed<'run>,
    pub(super) machine: &'run Machine,
    pub(super) is_requested: bool,
}

impl<'run> Deref for Lifecycle<'run> {
    type Target = Claimed<'run>;

    fn deref(&self) -> &Claimed<'run> { &self.claimed }
}

impl Lifecycle<'_> {
    pub(super) const fn name(&self) -> &Name { self.machine.id.name() }

    // --- [STAGES]

    pub(super) async fn advance(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let operation = step.change.work_of::<MachineOperation>().ok_or_else(|| refused(self.name(), "has a record of another kind where its changes stand"))?;
        let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: MachineStage| {
            let performed = boxed(|| self.perform(step, operation, stage.clone())).await;
            performed.or_else(|obstacle| obstacle.at(stage))
        };
        step.proceed(operation.first(self.was_drained()), performing, |stage, cause| operation.undo(stage, cause)).await
    }

    async fn perform(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        operation: &MachineOperation,
        stage: MachineStage,
    ) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        if stage.properties().claims_workloads && !self.claim.writes(&Address::from(&self.machine.id)) {
            return Err(Obstacle::wait(Until::NextRun, "it claims what the machine holds next"));
        }
        if matches!(stage, MachineStage::Fencing | MachineStage::Starting { .. } | MachineStage::Reserving { .. }) && self.answers(&state).await {
            self.withdraw_archives(step.request.id).await?;
            return Ok(Next::Stage(MachineStage::returning(BTreeSet::new())));
        }
        let next = match stage {
            // --- [ADDITION]
            MachineStage::Installing => {
                self.install().await?.iter().for_each(|(owner, reason)| tracing::warn!(machine = %self.machine.id, %owner, reason, "does not run on a new server yet"));
                self.admit_to_hosted_servers(self.machine).await?.ready()?;
                if *operation == MachineOperation::Addition(MachineAddition::Build) {
                    return Ok(Next::Complete(Outputs::default()));
                }
                MachineStage::Serving { checked: Timestamp::now(), down: BTreeMap::new(), running: BTreeSet::new() }
            }
            // --- [LOSS]
            MachineStage::Fencing => return self.moving_copies(async |_| self.prove_lost(operation).await).await,
            MachineStage::Starting { since } => {
                let starting = async |relieved: &CancellationToken| {
                    relieved.cancelled().await;
                    let started = self.start(step, since).await;
                    let withdrawn = self.withdraw_restores(self.machine).await;
                    if let Err(Obstacle::Failure(_)) = started { started } else { withdrawn.map_err(Obstacle::from).and(started) }
                };
                return self.moving_copies(starting).await;
            }
            MachineStage::Reserving { abandoned } => return self.moving_copies(async |_| self.reserve(step, &abandoned).await).await,
            // --- [REPLACEMENT]
            MachineStage::Ordering { drained } => {
                if !step.has_created::<machines::Machine>() {
                    require_replaceable(&state, self.machine, true)?;
                    state.server(&self.machine.id).ok_or_else(|| refused(self.name(), "has no recorded server"))?;
                    self.require_ending(&state).await?;
                }
                MachineStage::Connecting { successor: self.order_server(self.machine, &state, step).await?, drained }
            }
            MachineStage::Connecting { successor, .. } => {
                let mut succeeded = Snapshot::clone(&state);
                successor.take_place(&self.machine.id, &mut succeeded);
                step.bounded(Box::pin(self.first_login(self.machine, (&succeeded).into()))).await.map_err(DeploymentError::from)??;
                MachineStage::Moving { successor }
            }
            MachineStage::Moving { successor } => {
                let former = state.server(&self.machine.id).cloned().ok_or_else(|| refused(self.name(), "has no recorded server"))?;
                self.vacate().await?.ready()?;
                self.leave().await?;
                MachineStage::Replacing { former, successor: Some(successor) }
            }
            MachineStage::Replacing { former, successor } => {
                if let Some(successor) = &successor
                    && state.server(&self.machine.id) == Some(&former)
                    && let Err(kept) = self.require_empty(&state)
                {
                    return Ok(kept.at(MachineStage::Moving { successor: successor.clone() })?);
                }
                self.retire(step, &former, successor.as_deref()).await?;
                self.install().await?;
                MachineStage::returning(BTreeSet::new())
            }
            MachineStage::Dismissing { successor, reason, next } => {
                let capacity = successor.as_ref().map_or(&self.machine.capacity, |successor| &successor.order.capacity);
                Box::pin(servers::dismiss(&self.accounts, capacity, successor.as_ref().map(|successor| &successor.object), step)).await?;
                return Ok(next.map_or(Next::Undone { reason }, |next| Next::Stage(*next)));
            }
            // --- [DEPARTURE]
            MachineStage::Draining => self.drain(operation, &state).await?,
            MachineStage::Stopping { since: None } => {
                self.release_mounts(&state, self.machine).await;
                if state.server(&self.machine.id).is_some() {
                    self.switch(step, Power::Off).await?;
                    MachineStage::Drained
                } else {
                    self.shut_down(&state).await?;
                    MachineStage::Stopping { since: Some(Timestamp::now()) }
                }
            }
            MachineStage::Stopping { since: Some(since) } if self.answers(&state).await => {
                let (environment, machine) = (self.environment.id.name(), &self.machine.id);
                let remedy = || {
                    action(format_args!("it still answers since it was told to shut down at {since}. Switch it off yourself, or bring it back with `zirbana machine return {environment} {machine}`"))
                };
                (!is_overdue(self.machine, since, Timestamp::now())).ok_or_else(remedy)?;
                return Err(Obstacle::wait(Until::After(PROGRESS), "it shuts down"));
            }
            MachineStage::Stopping { since: Some(_) } => MachineStage::Drained,
            MachineStage::Drained => return Err(self.stay(operation, &state)),
            MachineStage::Updating { maintenance, running } => return self.update(*maintenance, running).await,
            MachineStage::Resizing => match self.install().await {
                Err(failure) if !resizes::is_refused(&self.state(), &self.machine.id) => return Err(failure.into()),
                Ok(_) | Err(_) => MachineStage::returning(BTreeSet::new()),
            },
            MachineStage::Removing { reason } => {
                if reason.is_none()
                    && let Err(kept) = self.require_empty(&state)
                {
                    return Ok(kept.at(MachineStage::Draining)?);
                }
                if let Some(former) = state.server(&self.machine.id) {
                    self.retire(step, former, None).await?;
                }
                self.dismiss_from_hosted_servers(self.machine).await?.ready()?;
                return Ok(reason.map_or_else(|| Next::Complete(Outputs::default()), |reason| Next::Undone { reason }));
            }
            // --- [RETURN]
            MachineStage::Returning { running, .. } => {
                if !matches!(operation, MachineOperation::Loss(_)) && !self.answers(&state).await {
                    let is_own = state.server(&self.machine.id).is_some_and(|server| server.owner.is_some());
                    is_own.ok_or_else(|| action("it does not answer, and only its owner can start it"))?;
                    self.switch(step, Power::On).await?;
                    return Err(soon("it starts"));
                }
                let down = self.restore(&running).await?;
                if !self.state().takes_work_again(&self.machine.id) {
                    return Ok(Next::Complete(Outputs::default()));
                }
                MachineStage::Serving { checked: Timestamp::now(), down, running }
            }
            MachineStage::Serving { checked, down, running } => return self.serve(checked, down, running).await,
        };
        Ok(Next::Stage(next))
    }

    fn was_drained(&self) -> bool {
        let state = self.state();
        let former = state.record(&Address::from(&self.machine.id).operation()).and_then(|record| record.latest.as_ref());
        let was_leaving = |former: &Request<Infrastructure>| {
            matches!(former.work_of::<MachineOperation>(), Some(MachineOperation::Change(MachineChange::Drain { .. })))
                && former.receipt_of::<MachineOperation>().is_some_and(|stage| stage.properties().compensation == Compensation::Return)
        };
        former.is_some_and(was_leaving) || state.resumed(&self.machine.id).is_some()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOSS]

impl Lifecycle<'_> {
    async fn moving_copies(
        &self,
        work: impl AsyncFnOnce(&CancellationToken) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>>,
    ) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let (relieved, ended) = (CancellationToken::new(), CancellationToken::new());
        let working = async {
            let worked = Box::pin(work(&relieved)).await;
            ended.cancel();
            worked
        };
        let moving = async {
            let mut blocked = self.blocked().await;
            relieved.cancel();
            while ended.run_until_cancelled(sleep(PAUSE)).await.is_some() {
                blocked = self.blocked().await;
            }
            blocked
        };
        let (worked, blocked) = tokio::join!(working, Box::pin(moving));
        let explained = |reason: String, blocked: String| format!("{reason}. Its copies do not all run elsewhere: {blocked}");
        match (worked, blocked) {
            (Ok(Next::Wait { stage, until, reason }), Some(blocked)) => Ok(Next::Wait { stage, until, reason: explained(reason, blocked) }),
            (Err(Obstacle::Wait { until, reason }), Some(blocked)) => Err(Obstacle::Wait { until, reason: explained(reason, blocked) }),
            (worked, _) => worked,
        }
    }

    async fn blocked(&self) -> Option<String> {
        let leaving = tokio::join!(self.give_up_node(self.machine), self.relieve());
        let blocked = match DeploymentError::collected(<[_; 2]>::from(leaving)).map(|leaving| leaving.into_iter().collect()) {
            Ok(Vacancy::Ready) => None,
            Ok(Vacancy::Waiting { reason }) => Some(reason),
            Err(failure) => Some(Report::new(failure).to_string()),
        };
        blocked.inspect(|reason| tracing::warn!(machine = %self.machine.id, reason, "copies of a lost machine do not all run elsewhere yet"))
    }

    async fn prove_lost(&self, operation: &MachineOperation) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let fenced = self.fence(self.claim, self.name(), &BTreeSet::new(), limit(self.machine)).await;
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        match fenced {
            Ok(_) if self.awaits_takeover(&state, &self.machine.id) => Err(soon("another member takes over the databases that wrote there")),
            Ok(_) => Ok(Next::Stage(match operation {
                MachineOperation::Loss(MachineLoss { abandons: Some(abandoned), .. }) => MachineStage::Reserving { abandoned: abandoned.clone() },
                MachineOperation::Loss(_) | MachineOperation::Addition(_) | MachineOperation::Change(_) => MachineStage::Starting { since: Timestamp::now() },
            })),
            Err(unproven @ FenceError::Unproven { .. }) => {
                let admitted = match self.shut_out(self.machine).await {
                    Ok(true) => String::new(),
                    Ok(false) => ". Its mesh still admits it, as nothing else could bring it back".to_owned(),
                    Err(failure) => format!(". It did not leave its mesh: {}", Report::new(failure)),
                };
                Err(action(format_args!("{unproven}{admitted}")))
            }
            Err(FenceError::Failed(failure)) => Err(failure.into()),
        }
    }

    async fn start(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, since: Timestamp) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        let server = state.server(&self.machine.id).filter(|server| server.owner.is_some()).ok_or_else(|| action("its server belongs to somebody else, who alone can start it"))?;
        let condition = state.condition(self.name());
        if let Some((writer, _)) = barred(condition).find(|(_, evidence)| !matches!(evidence, Evidence::Excluded { .. })) {
            return self.remedy(&state, format_args!("{writer} went on elsewhere and would write here again after a start"));
        }
        let mut leaving = condition.into_iter().flat_map(|condition| condition.fences.keys()).filter_map(|writer| state.volumes.named_at(writer)).map(VolumeEntry::from);
        if let Some(volume) = leaving.find(|volume| volume.machine() == Some(self.name())) {
            return Ok(soon(format_args!("{} leaves it first", volume.owner())).at(MachineStage::Starting { since: Timestamp::now() })?);
        }
        let account = self.accounts.compute(&self.machine.capacity, Some(&server.identity.id)).await.map_err(DeploymentError::from)?;
        let machines = account.machines();
        match servers::current(machines, server).await?.map(|current| machines.compare(&current, &Change::Power(Power::On)).status()) {
            None => return self.remedy(&state, "its supplier no longer has it"),
            Some(_) if is_overdue(self.machine, since, Timestamp::now()) => return self.remedy(&state, format_args!("it does not answer since its start at {since}")),
            Some(SyncStatus::Synced | SyncStatus::Progressing) => (),
            Some(SyncStatus::OutOfSync | SyncStatus::Refused(_)) => {
                self.lift_fences(self.name(), &BTreeSet::from([Address::from(&self.machine.id)])).await?;
                servers::switch(machines, server, Power::On, step).await?;
            }
        }
        Err(soon("it starts"))
    }

    fn remedy(&self, state: &Snapshot, finding: impl Display) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let local = state.volumes.owners_on(self.name());
        let review = || format!("Review `zirbana machine replace {} {}`", self.environment.id.name(), self.machine.id);
        let refusal = match (self.environment.recovery.automatic(), &self.machine.capacity) {
            _ if !is_ordered(self.machine) => UNORDERED.to_owned(),
            (None | Some(AutomaticRecovery { replace: false, .. }), _) => format!("`recovery` leaves its replacement to you. {}", review()),
            (_, Capacity::Hostinger(_)) => format!("a new server is paid for a whole term. {}", review()),
            _ if !local.is_empty() => format!("it holds {}, which only an archive can bring back. {}", local.iter().format(", "), review()),
            _ => return Ok(Next::Stage(MachineStage::Reserving { abandoned: BTreeSet::new() })),
        };
        Err(action(format_args!("{finding}, and {refusal}")))
    }

    async fn reserve(&self, step: &Step<'_, Infrastructure, DeploymentError>, abandoned: &BTreeSet<Address>) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        is_ordered(self.machine).ok_or_else(|| action(UNORDERED))?;
        self.require_ending(&state).await?;
        let former = state.server(&self.machine.id).cloned().ok_or_else(|| action("no server of it is recorded"))?;
        self.withdraw_restores(self.machine).await?.ready()?;
        self.reserve_archives(&self.machine.id, abandoned, step.request.id).await?;
        Ok(Next::Stage(MachineStage::Replacing { former, successor: None }))
    }
}

// --- [DEPARTURE]

impl Lifecycle<'_> {
    async fn drain(&self, operation: &MachineOperation, state: &Snapshot) -> Result<MachineStage, Obstacle<DeploymentError>> {
        let MachineOperation::Change(change) = operation else { return Err(refused(self.name(), "is not on its way out of service").into()) };
        if matches!(change, MachineChange::Drain { off: true } | MachineChange::Retirement) {
            (!state.is_only_entrance(&self.machine.id)).ok_or_else(|| action("it is the only entrance, so all hostnames would go offline. Add another entrance first"))?;
            state.mounted_elsewhere(self.name(), |_| false).map_or(Ok(()), |served| Err(action(served)))?;
        }
        if *change == (MachineChange::Drain { off: true }) {
            self.objection(self.machine, Ending::Cut).await?.map_or(Ok(()), |objection| Err(action(objection)))?;
        }
        self.vacate().await?.ready()?;
        Ok(match change {
            MachineChange::Drain { off: true } => MachineStage::Stopping { since: None },
            MachineChange::Drain { off: false } => MachineStage::Drained,
            MachineChange::Replacement => MachineStage::Ordering { drained: true },
            MachineChange::Resize => MachineStage::Resizing,
            MachineChange::Update => self.prepare().await?,
            MachineChange::Retirement => {
                self.leave().await?;
                MachineStage::Removing { reason: None }
            }
        })
    }

    async fn relieve(&self) -> Result<Vacancy, DeploymentError> {
        let leaving = [self.vacate_entrance(self.machine).await, self.converge_copies_on(self.machine).await];
        Ok(DeploymentError::collected(leaving)?.into_iter().collect())
    }

    async fn vacate(&self) -> Result<Vacancy, DeploymentError> {
        let leaving = [self.relieve().await, self.vacate_node(self.machine).await, self.vacate_databases(self.machine).await];
        Ok(DeploymentError::collected(leaving)?.into_iter().collect())
    }

    async fn leave(&self) -> Result<(), Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        self.require_empty(&state)?;
        self.require_ending(&state).await?;
        self.withdraw_restores(self.machine).await?.ready()
    }

    fn require_empty(&self, state: &Snapshot) -> Result<(), Obstacle<DeploymentError>> {
        let local = state.volumes.owners_on(self.name());
        local.is_empty().ok_or_else(|| action(format_args!("it holds {}. Move that to another machine first", local.iter().format(", "))))?;
        self.require_settled(state)
    }

    fn require_settled(&self, state: &Snapshot) -> Result<(), Obstacle<DeploymentError>> {
        let address = Address::from(&self.machine.id);
        let is_unsettled = |(recorded, record): &(&Address, &Record<Infrastructure>)| address.contains(recorded) && (!record.abandoned.is_empty() || record.open().is_some_and(Request::is_sent));
        let unsettled = state.records.iter().find(is_unsettled);
        unsettled.map_or(Ok(()), |(order, _)| Err(action(format_args!("{order} has an order that nobody settled. Settle it first"))))
    }

    async fn require_ending(&self, state: &Snapshot) -> Result<(), Obstacle<DeploymentError>> {
        self.require_settled(state)?;
        self.objection(self.machine, Ending::Deletion).await?.map_or(Ok(()), |objection| Err(action(objection)))
    }

    fn stay(&self, operation: &MachineOperation, state: &Snapshot) -> Obstacle<DeploymentError> {
        let copies = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(|member| member.on.try_as_machine_ref() == Some(&self.machine.id)));
        let staying = state.programs_on(&self.machine.id).chain(copies.map(|(process, _)| process.clone())).collect::<BTreeSet<_>>();
        let subject = if *operation == MachineOperation::Change(MachineChange::Drain { off: true }) { "Down with it" } else { "Still there" };
        let staying = if staying.is_empty() { String::new() } else { format!(". {subject}: {}", staying.iter().format(", ")) };
        Obstacle::wait(Until::NextRun, format_args!("it stays out of service until `zirbana machine return {} {}`{staying}", self.environment.id.name(), self.machine.id))
    }
}

// --- [RETURN]

impl Lifecycle<'_> {
    async fn restore(&self, running: &BTreeSet<ServiceId>) -> Result<BTreeMap<Address, String>, Obstacle<DeploymentError>> {
        let machine = self.machine;
        self.quell().await?;
        let admitted = self.admit_to_hosted_servers(machine).await;
        self.settle_restores(machine).await?.ready()?;
        let down = self.down(running).await?;
        let down = down.into_iter().chain(self.rejoin_databases(machine).await?).collect();
        let arriving = [admitted, self.converge_copies_on(machine).await, self.readmit_node(machine).await];
        let entered = match self.readmit_entrance(machine).await {
            Err(failure) if self.state().entrance(&machine.id).is_some_and(|entrance| entrance.withdrawal.is_none()) => {
                tracing::warn!(machine = %machine.id, error = %Report::new(failure), "visitors are not led to the entrance of a machine that returns yet");
                Ok(Vacancy::Ready)
            }
            entered => entered,
        };
        DeploymentError::collected(arriving.into_iter().chain([entered]))?.into_iter().collect::<Vacancy>().ready()?;
        self.lift_fences(self.name(), &BTreeSet::from([Address::from(&machine.id)])).await?;
        Ok(down)
    }

    async fn quell(&self) -> Result<(), Obstacle<DeploymentError>> {
        let ended = self.end_unrecorded(self.machine, limit(self.machine)).await;
        ended.map_err(|failure| soon(format_args!("copies that went on elsewhere have not ended there: {}", Report::new(failure))))?;
        let moved = barred(self.state().condition(self.name())).map(|(writer, _)| writer.clone()).collect::<BTreeSet<_>>();
        if moved.is_empty() {
            return Ok(());
        }
        let holding = match self.claim.beside(moved.iter().map(Address::operation).collect()).await {
            Err(held @ StateFailure::Held { .. }) => return Err(soon(held)),
            claimed => claimed.map_err(DeploymentError::from)?,
        };
        let fenced = match self.fence(&holding, self.name(), &moved, limit(self.machine)).await {
            Ok(_) => Ok(None),
            Err(unproven @ FenceError::Unproven { .. }) => Ok(Some(unproven.to_string())),
            Err(FenceError::Failed(failure)) => Err(failure),
        };
        holding.finish(fenced).await?.map_or(Ok(()), |reason| Err(soon(reason)))
    }

    async fn serve(&self, checked: Timestamp, down: BTreeMap<Address, String>, running: BTreeSet<ServiceId>) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let now = Timestamp::now();
        let is_due = !down.is_empty() && (self.is_requested || now > checked + RECHECK);
        let (checked, down) = if is_due { (now, self.down(&running).await?) } else { (checked, down) };
        let serving = [self.converge_copies_on(self.machine).await, self.readmit_entrance(self.machine).await];
        let serving = DeploymentError::collected(serving)?.into_iter().collect::<Vacancy>().ready();
        let broken = down.iter().format_with("; ", |(owner, reason), out| out(&format_args!("{owner} does not run there: {reason}"))).to_string();
        let served = serving.and_then(|()| broken.is_empty().ok_or_else(|| action(broken)));
        Ok(match served {
            Ok(()) => Next::Complete(Outputs::default()),
            Err(obstacle) => obstacle.at(MachineStage::Serving { checked, down, running })?,
        })
    }

    async fn down(&self, running: &BTreeSet<ServiceId>) -> Result<BTreeMap<Address, String>, DeploymentError> {
        let down = self.install().await?;
        let stopped = self.resume(running).await?.into_iter().map(|daemon| (daemon, "it ran before and does not start again".to_owned()));
        Ok(stopped.chain(down).collect())
    }

    async fn install(&self) -> Result<BTreeMap<Address, String>, DeploymentError> {
        let state = self.state();
        let workloads = state.programs_on(&self.machine.id).collect::<BTreeSet<_>>();
        let Outcome { unfinished, failures, .. } = self.converge_machine(self.machine).await?;
        let owner = |address: &Address| match address.segments() {
            [root @ Segment::App(_), ..] => Some(root.clone().into()),
            [Segment::SharedFilesystem(_), Segment::Machine(_)] => Some(address.clone()),
            _ => workloads.iter().find(|workload| workload.contains(address)).cloned(),
        };
        let (down, unready): (Vec<_>, BTreeMap<_, _>) = unfinished.into_iter().partition_map(|(address, unfinished)| match owner(&address) {
            Some(owner) => Either::Left((owner, unfinished)),
            None => Either::Right((address, unfinished)),
        });
        DeploymentError::all(Outcome { unfinished: unready, failures, ..Outcome::default() }.into_errors())?;
        let reasons = down.into_iter().rev().map(|(owner, unfinished)| match unfinished {
            Unfinished::Pending(error) | Unfinished::Failed(error) => (owner, Report::new(error).to_string()),
            Unfinished::Withheld(needs) => (owner, format!("it needs {}", needs.keys().format(", "))),
            Unfinished::Rolling(rollout) => (owner, rollout.to_string()),
        });
        Ok(reasons.collect())
    }
}

// --- [SERVER]

impl Lifecycle<'_> {
    async fn answers(&self, state: &Snapshot) -> bool {
        let connecting = async {
            let client = self.open(self.machine, state.into()).await?;
            Ok::<_, DeploymentError>(Boot::observe(&client.into()).await?)
        };
        timeout(PAUSE, connecting).await.is_ok_and(|answer| answer.is_ok())
    }

    async fn shut_down(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        let requesting = async { Ok::<_, DeploymentError>(Units::connect(&self.connect(state).await?, Scope::System).await?.shut_down(Shutdown::PowerOff).await?) };
        match requesting.await {
            Err(failure) if self.answers(state).await => Err(failure),
            Ok(()) | Err(_) => Ok(()),
        }
    }

    async fn switch(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, power: Power) -> Result<(), DeploymentError> {
        let state = self.state();
        let server = state.server(&self.machine.id).filter(|server| server.owner.is_some()).ok_or_else(|| refused(self.name(), "has a server of somebody else, who alone can switch it"))?;
        let account = self.accounts.compute(&self.machine.capacity, Some(&server.identity.id)).await?;
        servers::switch(account.machines(), server, power, step).await
    }

    async fn retire(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, former: &ObjectReference, successor: Option<&Successor>) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(order) = state.server(&self.machine.id).filter(|server| *server == former).and_then(|_| state.work_of::<MachineOrder>(&Address::from(&self.machine.id))) else { return Ok(()) };
        let storage = if state.volumes.owners_on(self.name()).is_empty() { StorageDisposition::Delete } else { StorageDisposition::Retain };
        self.release_mounts(&state, self.machine).await;
        self.leave_meshes(self.name(), None, |member| state.is_departing(member)).await?;
        servers::retire(&self.accounts, &order.capacity, storage, former, step).await?;
        self.forget_server(&self.machine.id, successor).await
    }
}

// --- [OBSTACLES]

impl Vacancy {
    fn ready(self) -> Result<(), Obstacle<DeploymentError>> {
        match self {
            Self::Ready => Ok(()),
            Self::Waiting { reason } => Err(soon(reason)),
        }
    }
}

pub(super) fn action(reason: impl Display) -> Obstacle<DeploymentError> { Obstacle::wait(Until::Action, reason) }

fn soon(reason: impl Display) -> Obstacle<DeploymentError> { Obstacle::wait(Until::After(PAUSE), reason) }

fn barred(condition: Option<&Condition>) -> impl Iterator<Item = (&Address, &Evidence)> {
    let went_on = |(writer, Fenced { evidence, .. }): &(&Address, &Fenced)| match (writer.root(), evidence) {
        (Segment::Machine(_), _) | (Segment::Volume(_), Evidence::Off { .. }) | (_, Evidence::Halted | Evidence::Gone { .. }) => false,
        (_, Evidence::Suspended { .. } | Evidence::Excluded { .. }) => true,
        (_, Evidence::Off { .. } | Evidence::Attested { .. }) => !guards_itself(writer),
    };
    condition.into_iter().flat_map(|condition| &condition.fences).filter(went_on).map(|(writer, fenced)| (writer, &fenced.evidence))
}
