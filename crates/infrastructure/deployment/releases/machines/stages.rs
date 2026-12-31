use core::fmt::Display;
use core::ops::Deref;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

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
use zirbana_compute::fencing::Evidence::{Gone, Off, Suspended};
use zirbana_compute::machines::{self, Change, Power};
use zirbana_maintenance::Boot;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Obstacle, Until};
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::ServiceId;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{Shutdown, Units};

use super::replacements::{UNORDERED, require_replaceable};
use super::{PAUSE, PROGRESS, is_overdue, limit, resizes};
use crate::DeploymentError;
use crate::accounts::providers::Account;
use crate::host::boxed;
use crate::machines::servers::{self, is_ordered};
use crate::operator::Claimed;
use crate::releases::{Outcome, Unfinished};
use crate::state::Snapshot;
use crate::state::availability::{Condition, Evidence, Fenced, guards_itself};
use crate::state::work::Infrastructure;
use crate::state::work::lifecycle::{MachineAddition, MachineChange, MachineLoss, MachineOperation, MachineStage, Successor};
use crate::state::work::machines::MachineOrder;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RECHECK: Duration = Duration::from_mins(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Lifecycle<'run> {
    pub(super) claimed: Claimed<'run>,
    pub(super) machine: &'run Machine,
}

impl<'run> Deref for Lifecycle<'run> {
    type Target = Claimed<'run>;

    fn deref(&self) -> &Claimed<'run> { &self.claimed }
}

impl Lifecycle<'_> {
    pub(super) const fn name(&self) -> &Name { self.machine.id.name() }

    // --- [STAGES]

    pub(super) async fn advance(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let operation = step.work::<MachineOperation>()?;
        let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: MachineStage| {
            let performed = boxed(|| self.perform(step, operation, stage.clone())).await;
            performed.or_else(|obstacle| settled(obstacle).at(stage))
        };
        step.proceed(operation.first().clone(), performing, |stage, cause| stage.undo(operation, cause)).await
    }

    async fn perform(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        operation: &MachineOperation,
        stage: MachineStage,
    ) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        if stage.claims_workloads() && !self.claim.writes(&Address::from(&self.machine.id)) {
            return Err(Obstacle::wait(Until::NextRun, "it claims what the machine holds next"));
        }
        let next = match stage {
            // --- [ADDITION]
            MachineStage::Installing => {
                let down = self.install().await?;
                down.iter().for_each(|(owner, reason)| tracing::warn!(machine = %self.machine.id, %owner, reason, "does not run on a new server yet"));
                self.admit_to_hosted_servers(self.machine).await?;
                if *operation == MachineOperation::Addition(MachineAddition::Build) {
                    return Ok(Next::Complete(Outputs::default()));
                }
                let installed = Timestamp::now();
                MachineStage::Serving { since: installed, checked: installed, down, running: BTreeSet::new() }
            }
            // --- [LOSS]
            MachineStage::Fencing | MachineStage::Starting { .. } | MachineStage::Reserving if self.answers(&state).await => {
                self.withdraw_archives(step.request.id).await?;
                MachineStage::returning(BTreeSet::new())
            }
            MachineStage::Fencing => self.moving_copies(async |_| self.prove_lost(operation).await).await?,
            MachineStage::Starting { since } => {
                let starting = async |relieved: &CancellationToken| {
                    relieved.cancelled().await;
                    let started = self.start(step, since).await;
                    let withdrawn = DeploymentError::waited(self.withdraw_restores(self.machine).await);
                    if let Err(Obstacle::Failure(_)) = started { started } else { withdrawn.map_err(Obstacle::from).and(started) }
                };
                self.moving_copies(starting).await?
            }
            MachineStage::Reserving => self.moving_copies(async |_| self.reserve(step, operation).await).await?,
            // --- [REPLACEMENT]
            MachineStage::Ordering => {
                if !step.has_created::<machines::Machine>() {
                    require_replaceable(&state, self.machine, operation)?;
                    state.server(&self.machine.id).ok_or_else(|| DeploymentError::refused(self.name(), "has no recorded server"))?;
                    self.require_ending(self.unsettled(&state), Ending::Deletion).await?;
                }
                MachineStage::Connecting(self.order_server(self.machine, &state, step).await?)
            }
            MachineStage::Connecting(successor) => {
                let mut succeeded = Snapshot::clone(&state);
                successor.take_place(&self.machine.id, &mut succeeded);
                step.bounded(Box::pin(self.first_login(self.machine, (&succeeded).into()))).await.map_err(DeploymentError::from)??;
                MachineStage::Moving(successor)
            }
            MachineStage::Moving(successor) => {
                let former = state.server(&self.machine.id).cloned().ok_or_else(|| DeploymentError::refused(self.name(), "has no recorded server"))?;
                self.vacate().await?;
                self.leave().await?;
                MachineStage::Replacing { former, successor: Some(successor) }
            }
            MachineStage::Replacing { former, successor: Some(successor) } if state.server(&self.machine.id) == Some(&former) && self.occupied(&state).is_some() => MachineStage::Moving(successor),
            MachineStage::Replacing { former, successor } => {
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
            MachineStage::Removing { reason: None } if self.occupied(&state).is_some() => MachineStage::Draining,
            MachineStage::Removing { reason } => {
                if let Some(former) = state.server(&self.machine.id) {
                    self.retire(step, former, None).await?;
                }
                self.dismiss_from_hosted_servers(self.machine).await?;
                return Ok(reason.map_or_else(|| Next::Complete(Outputs::default()), |reason| Next::Undone { reason }));
            }
            // --- [RETURN]
            MachineStage::Returning { since, mut down, running } => {
                if !matches!(operation, MachineOperation::Loss(_)) && !self.answers(&state).await {
                    self.switch(step, Power::On).await?;
                    return Err(soon("it starts"));
                }
                if let Err(obstacle) = self.restore(&running, &mut down).await {
                    return Ok(settled(obstacle).at(MachineStage::Returning { since, down, running })?);
                }
                if !self.state().target(self.machine).takes_work_again() {
                    self.readmit_entrance(self.machine).await?;
                    return Ok(Next::Complete(Outputs::default()));
                }
                MachineStage::Serving { since, checked: Timestamp::now(), down, running }
            }
            MachineStage::Serving { since, checked, down, running } => return self.serve(&state, (since, checked), down, running).await,
        };
        Ok(Next::Stage(next))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOSS]

impl Lifecycle<'_> {
    async fn moving_copies(&self, work: impl AsyncFnOnce(&CancellationToken) -> Result<MachineStage, Obstacle<DeploymentError>>) -> Result<MachineStage, Obstacle<DeploymentError>> {
        let (relieved, ended) = (CancellationToken::new(), CancellationToken::new());
        let working = async {
            let worked = Box::pin(work(&relieved)).await.map_err(settled);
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
        worked.map_err(|obstacle| match (obstacle, blocked) {
            (Obstacle::Wait { until, reason }, Some(blocked)) => Obstacle::Wait { until, reason: format!("{reason}. Its copies do not all run elsewhere: {blocked}") },
            (obstacle, _) => obstacle,
        })
    }

    async fn blocked(&self) -> Option<String> {
        let leaving = tokio::join!(self.give_up_node(self.machine), self.relieve());
        let blocked = DeploymentError::collected::<(), ()>(<[_; 2]>::from(leaving)).err().map(|failure| reasons(&failure));
        blocked.inspect(|reason| tracing::warn!(machine = %self.machine.id, reason, "copies of a lost machine do not all run elsewhere yet"))
    }

    async fn prove_lost(&self, operation: &MachineOperation) -> Result<MachineStage, Obstacle<DeploymentError>> {
        let fenced = self.fence(self.claim, self.name(), &BTreeSet::new(), limit(self.machine)).await?;
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        match fenced {
            Ok(_) if self.awaits_takeover(&state, &self.machine.id) => Err(soon("another member takes over the databases that wrote there")),
            Ok(_) => Ok(match operation {
                MachineOperation::Loss(MachineLoss { abandons: Some(_), .. }) => MachineStage::Reserving,
                MachineOperation::Loss(_) | MachineOperation::Addition(_) | MachineOperation::Change(_) => MachineStage::Starting { since: None },
            }),
            Err(unproven) => {
                let admitted = match self.shut_out(self.machine).await {
                    Ok(true) => String::new(),
                    Ok(false) => ". Its mesh still admits it, as nothing else could bring it back".to_owned(),
                    Err(failure) => format!(". It did not leave its mesh: {failure}"),
                };
                Err(action(format_args!("{unproven}{admitted}")))
            }
        }
    }

    async fn start(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, since: Option<Timestamp>) -> Result<MachineStage, Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        let (server, account) = self.own_server(&state).await?;
        let (machines, condition) = (account.machines(), state.condition(self.name()));
        if let Some((writer, _)) = barred(condition).find(|(_, evidence)| !matches!(evidence, Evidence::Excluded { .. })) {
            return self.remedy(&state, format_args!("{writer} went on elsewhere and would write here again after a start"));
        }
        let mut leaving = condition.fences.keys().filter_map(|writer| state.volumes.at(writer));
        if let Some(volume) = leaving.find(|volume| volume.machine() == Some(self.name())) {
            return Err(soon(format_args!("{} leaves it first", volume.owner())));
        }
        match servers::current(machines, server).await?.map(|current| machines.compare(&current, &Change::Power(Power::On)).status()) {
            None => return self.remedy(&state, "its supplier no longer has it"),
            Some(_) if let Some(since) = since.filter(|since| is_overdue(self.machine, *since, Timestamp::now())) =>
                return self.remedy(&state, format_args!("it does not answer since its start at {since}")),
            Some(SyncStatus::Synced | SyncStatus::Progressing) => (),
            Some(SyncStatus::OutOfSync | SyncStatus::Refused(_)) => {
                self.lift_fences(self.name(), &BTreeSet::from([Address::from(&self.machine.id)])).await?;
                servers::switch(machines, server, Power::On, step).await?;
            }
        }
        since.map_or_else(|| Ok(MachineStage::Starting { since: Some(Timestamp::now()) }), |_| Err(soon("it starts")))
    }

    fn remedy(&self, state: &Snapshot, finding: impl Display) -> Result<MachineStage, Obstacle<DeploymentError>> {
        let local = state.volumes.owners_on(self.name());
        let review = || format!("Review `zirbana machine replace {} {}`", self.environment.id.name(), self.machine.id);
        let refusal = match (self.environment.recovery.automatic(), &self.machine.capacity) {
            _ if !is_ordered(self.machine) => UNORDERED.to_owned(),
            (None | Some(AutomaticRecovery { replace: false, .. }), _) => format!("`recovery` leaves its replacement to you. {}", review()),
            (_, Capacity::Hostinger(_)) => format!("a new server is paid for a whole term. {}", review()),
            _ if !local.is_empty() => format!("it holds {}, which only an archive can bring back. {}", local.iter().format(", "), review()),
            _ => return Ok(MachineStage::Reserving),
        };
        Err(action(format_args!("{finding}, and {refusal}")))
    }

    async fn reserve(&self, step: &Step<'_, Infrastructure, DeploymentError>, operation: &MachineOperation) -> Result<MachineStage, Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        is_ordered(self.machine).ok_or_else(|| action(UNORDERED))?;
        self.require_ending(self.unsettled(&state), Ending::Deletion).await?;
        let former = state.server(&self.machine.id).cloned().ok_or_else(|| action("no server of it is recorded"))?;
        self.withdraw_restores(self.machine).await?;
        let abandoned = operation.try_as_loss_ref().and_then(|loss| loss.abandons.as_ref()).unwrap_or(const { &BTreeSet::new() });
        self.reserve_archives(&self.machine.id, abandoned, step.request.id).await?;
        Ok(MachineStage::Replacing { former, successor: None })
    }
}

// --- [DEPARTURE]

impl Lifecycle<'_> {
    async fn drain(&self, operation: &MachineOperation, state: &Snapshot) -> Result<MachineStage, Obstacle<DeploymentError>> {
        let MachineOperation::Change(change) = operation else { return Err(DeploymentError::refused(self.name(), "is not on its way out of service").into()) };
        match change {
            MachineChange::Drain { off: true } => self.require_ending(self.serving(state), Ending::Cut).await?,
            MachineChange::Retirement => self.require_ending(self.serving(state), Ending::Deletion).await?,
            MachineChange::Drain { off: false } | MachineChange::Replacement { .. } | MachineChange::Resize | MachineChange::Update => (),
        }
        self.vacate().await?;
        Ok(match change {
            MachineChange::Drain { off: true } => MachineStage::Stopping { since: None },
            MachineChange::Drain { off: false } => MachineStage::Drained,
            MachineChange::Replacement { .. } => MachineStage::Ordering,
            MachineChange::Resize => MachineStage::Resizing,
            MachineChange::Update => self.prepare().await?,
            MachineChange::Retirement => {
                self.leave().await?;
                MachineStage::Removing { reason: None }
            }
        })
    }

    async fn relieve(&self) -> Result<(), DeploymentError> { DeploymentError::collected([self.vacate_entrance(self.machine).await, self.relieve_copies(self.machine).await]) }

    async fn vacate(&self) -> Result<(), DeploymentError> { DeploymentError::collected([self.relieve().await, self.vacate_node(self.machine).await, self.vacate_databases(self.machine).await]) }

    async fn leave(&self) -> Result<(), Obstacle<DeploymentError>> {
        let state = self.claim.current().await.map_err(DeploymentError::from)?;
        self.require_ending(self.occupied(&state), Ending::Deletion).await?;
        Ok(self.withdraw_restores(self.machine).await?)
    }

    async fn require_ending(&self, held: Option<String>, ending: Ending) -> Result<(), Obstacle<DeploymentError>> {
        let held = match held {
            None => self.objection(self.machine, ending).await?,
            held => held,
        };
        held.map_or(Ok(()), |held| Err(action(held)))
    }

    fn serving(&self, state: &Snapshot) -> Option<String> {
        let is_only_entrance = state.is_only_entrance(&self.machine.id).then(|| "it is the only entrance, so all hostnames would go offline. Add another entrance first".to_owned());
        is_only_entrance.or_else(|| state.mounted_elsewhere(self.name(), |_| false))
    }

    fn occupied(&self, state: &Snapshot) -> Option<String> {
        let local = state.volumes.owners_on(self.name());
        if local.is_empty() { self.unsettled(state) } else { Some(format!("it holds {}. Move that to another machine first", local.iter().format(", "))) }
    }

    fn unsettled(&self, state: &Snapshot) -> Option<String> {
        let address = Address::from(&self.machine.id);
        let is_unsettled = |record: &Record<Infrastructure>| !record.abandoned.is_empty() || record.open().is_some_and(Request::is_sent);
        let (order, _) = state.records.iter().find(|(recorded, record)| address.contains(recorded) && is_unsettled(record))?;
        Some(format!("{order} has an order that nobody settled. Settle it first"))
    }

    fn stay(&self, operation: &MachineOperation, state: &Snapshot) -> Obstacle<DeploymentError> {
        let copies = state.copies().filter(|(.., member)| member.on.try_as_machine_ref() == Some(&self.machine.id)).map(|(process, ..)| process.clone());
        let staying = state.programs_on(&self.machine.id).chain(copies).collect::<BTreeSet<_>>();
        let subject = if *operation == MachineOperation::Change(MachineChange::Drain { off: true }) { "Down with it" } else { "Still there" };
        let staying = if staying.is_empty() { String::new() } else { format!(". {subject}: {}", staying.iter().format(", ")) };
        Obstacle::wait(Until::NextRun, format_args!("it stays out of service until `zirbana machine return {} {}`{staying}", self.environment.id.name(), self.machine.id))
    }
}

// --- [RETURN]

impl Lifecycle<'_> {
    async fn restore(&self, running: &BTreeSet<ServiceId>, down: &mut BTreeMap<Address, String>) -> Result<(), Obstacle<DeploymentError>> {
        let machine = self.machine;
        self.quell().await?;
        let admitted = self.admit_to_hosted_servers(machine).await;
        self.settle_restores(machine).await?;
        let programs = self.down(running).await?;
        let programs = programs.into_iter().chain(self.rejoin_databases(machine).await?).collect_vec();
        let arriving = [admitted, self.return_copies(machine, down).await, self.readmit_node(machine).await, self.entrance_readiness(machine).await];
        DeploymentError::collected::<(), ()>(arriving)?;
        self.lift_fences(self.name(), &BTreeSet::from([Address::from(&machine.id)])).await?;
        down.extend(programs);
        Ok(())
    }

    async fn quell(&self) -> Result<(), Obstacle<DeploymentError>> {
        let ended = self.end_unrecorded(self.machine, limit(self.machine)).await;
        ended.map_err(|failure| soon(format_args!("copies that went on elsewhere have not ended there: {failure}")))?;
        let moved = barred(self.state().condition(self.name())).map(|(writer, _)| writer.clone()).collect::<BTreeSet<_>>();
        if moved.is_empty() {
            return Ok(());
        }
        let quelled = self.claim.beside(moved.iter().map(Address::operation), async |holding| {
            let fenced = self.fence(holding, self.name(), &moved, limit(self.machine)).await?;
            fenced.map(drop).map_err(DeploymentError::waiting)
        });
        Ok(quelled.await?)
    }

    async fn serve(
        &self,
        state: &Snapshot,
        (since, checked): (Timestamp, Timestamp),
        down: BTreeMap<Address, String>,
        running: BTreeSet<ServiceId>,
    ) -> Result<Next<MachineStage, Outputs<Infrastructure>>, Obstacle<DeploymentError>> {
        if let Some(reason) = DeploymentError::waited(self.entrance_readiness(self.machine).await)? {
            tracing::info!(machine = %self.machine.id, %reason, "its return goes on, as nothing else brings its entrance back");
            return Ok(Next::Stage(MachineStage::returning(running)));
        }
        let now = Timestamp::now();
        let is_starting = state.copies().any(|(.., member)| member.on.try_as_machine_ref() == Some(&self.machine.id) && member.awaited_until().is_some());
        let pause = checked.duration_since(since).unsigned_abs().min(RECHECK);
        let is_due = !down.is_empty() && (self.run.waits && !is_starting || now > checked + pause);
        let (checked, mut down) = if is_due { (now, self.down(&running).await?) } else { (checked, down) };
        let serving = [self.return_copies(self.machine, &mut down).await, self.readmit_entrance(self.machine).await];
        let serving = DeploymentError::collected::<(), ()>(serving).map_err(|failure| settled(failure.into()));
        let broken = down.iter().format_with("; ", |(owner, reason), out| out(&format_args!("{owner} does not run there: {reason}"))).to_string();
        let served = serving.and_then(|()| broken.is_empty().ok_or_else(|| action(broken)));
        Ok(match served {
            Ok(()) => Next::Complete(Outputs::default()),
            Err(obstacle) => obstacle.at(MachineStage::Serving { since, checked, down, running })?,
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
        let Outcome { unfinished, failures, .. } = self.converge_machine(self.machine, true).await?;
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
            Unfinished::Failed(error) => (owner, error.to_string()),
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

    async fn own_server<'state>(&self, state: &'state Snapshot) -> Result<(&'state ObjectReference, Account), Obstacle<DeploymentError>> {
        let server = state.server(&self.machine.id).filter(|server| server.owner.is_some()).ok_or_else(|| action("only its owner can switch its server on or off"))?;
        Ok((server, self.accounts.compute(state.capacity(self.machine), Some(&server.identity.id)).await.map_err(DeploymentError::from)?))
    }

    async fn switch(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, power: Power) -> Result<(), Obstacle<DeploymentError>> {
        let state = self.state();
        let (server, account) = self.own_server(&state).await?;
        Ok(servers::switch(account.machines(), server, power, step).await?)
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

fn settled(obstacle: Obstacle<DeploymentError>) -> Obstacle<DeploymentError> {
    match obstacle {
        Obstacle::Failure(failure) if failure.is_waiting() => soon(reasons(&failure)),
        obstacle => obstacle,
    }
}

fn reasons(failure: &DeploymentError) -> String { failure.causes().map(ToString::to_string).unique().join(", ") }

pub(super) fn action(reason: impl Display) -> Obstacle<DeploymentError> { Obstacle::wait(Until::Action, reason) }

fn soon(reason: impl Display) -> Obstacle<DeploymentError> { Obstacle::wait(Until::After(PAUSE), reason) }

fn barred(condition: &Condition) -> impl Iterator<Item = (&Address, &Evidence)> {
    let went_on = |(writer, Fenced { evidence, .. }): &(&Address, &Fenced)| match (writer.root(), evidence) {
        (Segment::Machine(_), _) | (Segment::Volume(_), Evidence::Supplier { reports: Off, .. }) | (_, Evidence::Halted | Evidence::Supplier { reports: Gone, .. }) => false,
        (_, Evidence::Supplier { reports: Suspended, .. } | Evidence::Excluded { .. }) => true,
        (_, Evidence::Supplier { reports: Off, .. } | Evidence::Attested { .. }) => !guards_itself(writer),
    };
    condition.fences.iter().filter(went_on).map(|(writer, fenced)| (writer, &fenced.evidence))
}
