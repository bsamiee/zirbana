use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use jiff::Timestamp;
use tokio::time::sleep;
use zirbana::machine::Machine;
use zirbana::reference::Address;
use zirbana_compute::fencing::Ending;
use zirbana_compute::machines::{Change, Power};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Cause, Next, Undo, Withdrawal};
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use super::{Lifecycle, Wanted, additions, awaiting, local, operation, proceed, replacements, resizes, resting, server, standing, waiting};
use crate::DeploymentError;
use crate::clusters;
use crate::continuity::recovery::withdraw_for;
use crate::continuity::{failover, refused};
use crate::host::{Run, boxed};
use crate::machines::fencing::objection;
use crate::machines::filesystems::exports;
use crate::operator::Operator;
use crate::state::availability::Vacancy;
use crate::state::work::lifecycle::{AdditionStage, ChangeStage, MachineAddition, MachineChange, Return};
use crate::state::work::{Infrastructure, Receipt, Work};
use crate::state::{Claim, Snapshot};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lifecycle<'_> {
    pub(super) async fn change(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, change: MachineChange) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let first = if change == MachineChange::Replacement { ChangeStage::Ordering { drained: self.is_drained(&self.claim.state()) } } else { ChangeStage::Draining };
        step.proceed(first, async |step, stage| boxed(|| self.move_on(step, change, stage)).await, undo).await
    }

    async fn move_on(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, change: MachineChange, stage: ChangeStage) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        let state = self.claim.current().await?;
        match stage {
            ChangeStage::Ordering { drained } => self.order_successor(step, &state, drained).await,
            ChangeStage::Starting { successor, .. } => self.start_successor(step, &state, successor).await,
            ChangeStage::Moving { successor } => self.move_to_successor(&state, successor).await,
            ChangeStage::Replacing { former, successor } => self.hand_over(step, &state, &former, successor).await,
            ChangeStage::Dismissing { successor, reason, next } => self.dismiss_successor(step, successor.as_deref(), (reason, next)).await,
            ChangeStage::Retiring if let Some(kept) = self.kept(&state) => Ok(awaiting(ChangeStage::Draining, kept)),
            ChangeStage::Draining if matches!(change, MachineChange::Drain { off: true } | MachineChange::Retirement) && state.is_only_entrance(&self.machine.id) =>
                Ok(awaiting(ChangeStage::Draining, "it is the only entrance, so all hostnames would go offline. Add another entrance first")),
            ChangeStage::Draining
                if matches!(change, MachineChange::Drain { off: true } | MachineChange::Retirement)
                    && let Some(served) = exports::mounted_elsewhere(&state, self.name(), |_| false) =>
                Ok(awaiting(ChangeStage::Draining, served)),
            ChangeStage::Draining
                if change == MachineChange::Drain { off: true }
                    && let Some(objection) = objection(self.operator, self.environment, self.claim, self.machine, Ending::Cut).await? =>
                Ok(awaiting(ChangeStage::Draining, objection)),
            ChangeStage::Draining => match (self.vacate().await?, change) {
                (Vacancy::Waiting { reason }, _) => Ok(waiting(ChangeStage::Draining, reason)),
                (Vacancy::Ready, MachineChange::Drain { off }) => {
                    if off {
                        exports::release_mounts(self.operator, &state, self.machine).await;
                        self.shut_down(step, &state).await?;
                    }
                    Ok(Next::Stage(ChangeStage::Drained))
                }
                (Vacancy::Ready, MachineChange::Resize) => Ok(Next::Stage(ChangeStage::Resizing)),
                (Vacancy::Ready, MachineChange::Update) => self.prepare().await.map(Next::Stage),
                (Vacancy::Ready, MachineChange::Replacement) => Ok(Next::Stage(ChangeStage::Ordering { drained: true })),
                (Vacancy::Ready, MachineChange::Retirement) if let Some(kept) = self.kept(&state) => Ok(awaiting(ChangeStage::Draining, kept)),
                (Vacancy::Ready, MachineChange::Retirement) => self.leave(ChangeStage::Draining, ChangeStage::Retiring).await,
            },
            ChangeStage::Drained => {
                let copies = state.replicas.iter().filter(|(_, replicas)| replicas.members.values().any(|member| member.on.try_as_machine_ref() == Some(&self.machine.id)));
                let staying = standing(&state, &self.machine.id).chain(copies.map(|(process, _)| process.clone())).collect::<BTreeSet<_>>();
                let subject = if change == (MachineChange::Drain { off: true }) { "Down with it" } else { "Still there" };
                let staying = if staying.is_empty() { String::new() } else { format!(". {subject}: {}", staying.iter().format(", ")) };
                Ok(resting(ChangeStage::Drained, format_args!("it stays out of service until `zirbana machine return {} {}`{staying}", self.environment.id.name(), self.machine.id)))
            }
            ChangeStage::Updating { maintenance, running } => self.update(*maintenance, running).await,
            ChangeStage::Resizing if !self.claim.writes(&Address::from(&self.machine.id)) => Ok(self.widened(ChangeStage::Resizing)),
            ChangeStage::Resizing => match self.install().await {
                Err(failure) if !resizes::is_refused(&self.claim.state(), &self.machine.id) => Err(failure),
                Ok(_) | Err(_) => Ok(Next::Stage(ChangeStage::Returning(Return { since: Timestamp::now(), running: BTreeSet::new() }))),
            },
            ChangeStage::Retiring => Ok(match self.remove(step).await? {
                Vacancy::Waiting { reason } => waiting(ChangeStage::Retiring, reason),
                Vacancy::Ready => Next::Complete(Outputs::default()),
            }),
            ChangeStage::Returning(returning) if !self.claim.writes(&Address::from(&self.machine.id)) => Ok(self.widened(ChangeStage::Returning(returning))),
            ChangeStage::Returning(returning) if !self.answers(&state).await => match server(&state, self.machine).and_then(|server| server.owner) {
                Some(_) => {
                    self.switch(step, Power::On).await?;
                    Ok(waiting(ChangeStage::Returning(returning), "it starts"))
                }
                None => Ok(awaiting(ChangeStage::Returning(returning), "it does not answer, and only its owner can start it")),
            },
            ChangeStage::Returning(returning) => Ok(match self.restore(&returning.running).await? {
                Err(awaited) => waiting(ChangeStage::Returning(returning), awaited),
                Ok(down) => Next::Stage(ChangeStage::Returned { checked: Timestamp::now(), down, running: returning.running }),
            }),
            ChangeStage::Returned { checked, down, running } => self.admit((checked, down), &running, |checked, down| ChangeStage::Returned { checked, down, running: running.clone() }).await,
        }
    }

    pub(super) fn kept(&self, state: &Snapshot) -> Option<String> {
        let local = local(state, self.name());
        (!local.is_empty()).then(|| format!("it holds {}. Move that to another machine first", local.iter().format(", "))).or_else(|| self.unsettled(state))
    }

    pub(super) async fn vacate(&self) -> Result<Vacancy, DeploymentError> {
        let Self { run, operator, claim, machine, .. } = *self;
        let leaving = [self.relieve().await, clusters::vacate(run, operator, claim, machine).await, failover::vacate(run, operator, claim, machine).await];
        Ok(DeploymentError::collected(leaving)?.into_iter().collect())
    }

    pub(super) async fn leave(&self, draining: ChangeStage, next: ChangeStage) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        if let Some(obstacle) = self.obstacle(&self.claim.state()).await? {
            return Ok(awaiting(draining, obstacle));
        }
        Ok(match withdraw_for(self.run, self.operator, self.machine).await? {
            Vacancy::Waiting { reason } => waiting(draining, reason),
            Vacancy::Ready => self.widened(next),
        })
    }

    async fn shut_down(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<(), DeploymentError> {
        if server(state, self.machine).is_some() {
            return self.switch(step, Power::Off).await;
        }
        let ending = async {
            if !self.answers(state).await {
                return Ok(());
            }
            let asked = self.host(state).await?.root().exec(["systemctl", "--no-block", "poweroff"]).await;
            asked.map(drop).or_else(|failure| if failure.is_connection_lost() { Ok(()) } else { Err(failure) })?;
            while self.answers(state).await {
                sleep(Duration::from_secs(1)).await;
            }
            Ok::<_, DeploymentError>(())
        };
        step.bounded(ending).await?
    }

    async fn switch(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, power: Power) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let server = server(&state, self.machine).filter(|server| server.owner.is_some()).ok_or_else(|| refused(self.name(), "has a server of somebody else, who alone can switch it"))?;
        let account = self.operator.connections(self.environment).accounts(self.machine).await?.compute(&self.machine.capacity, Some(&server.identity.id)).await?;
        let forced = matches!(power, Power::Off).then_some(Change::Power(Power::Cut));
        step.change(account.machines(), server, Change::Power(power), forced).await?;
        Ok(())
    }
}

fn undo(stage: ChangeStage, cause: Cause<'_, DeploymentError>) -> Undo<ChangeStage> {
    match (stage, cause) {
        (stage @ (ChangeStage::Ordering { .. } | ChangeStage::Starting { .. } | ChangeStage::Moving { .. }), cause) => replacements::undo(stage, cause),
        (
            ChangeStage::Draining | ChangeStage::Drained | ChangeStage::Updating { .. } | ChangeStage::Resizing | ChangeStage::Returning(_) | ChangeStage::Returned { .. },
            Cause::Withdrawn(Withdrawal::Superseded),
        ) => Undo::Nothing,
        (ChangeStage::Draining | ChangeStage::Drained, Cause::Withdrawn(Withdrawal::Requested(_))) => Undo::Stage(ChangeStage::Returning(Return { since: Timestamp::now(), running: BTreeSet::new() })),
        (
            ChangeStage::Draining
            | ChangeStage::Drained
            | ChangeStage::Updating { .. }
            | ChangeStage::Replacing { .. }
            | ChangeStage::Dismissing { .. }
            | ChangeStage::Resizing
            | ChangeStage::Retiring
            | ChangeStage::Returning(_)
            | ChangeStage::Returned { .. },
            _,
        ) => Undo::Irreversible,
    }
}

pub(crate) async fn withdraw(run: &Run, operator: &Operator<'_>, machine: &Machine, reason: &str, patience: Option<Duration>) -> Result<(), DeploymentError> {
    let address = operation(machine);
    let withdrawing = async |claim: &Claim| {
        let withdrawing = claim.record(&address, |record| match record.open().map(|request| (&request.work, request.receipt.as_ref())) {
            Some((Work::MachineAddition(_) | Work::MachineChange(_), None)) => {
                record.reject(reason.to_owned());
                Ok(())
            }
            Some(
                (Work::MachineAddition(_), Some(Receipt::MachineAddition(AdditionStage::Placing)))
                | (Work::MachineChange(_), Some(Receipt::MachineChange(ChangeStage::Dismissing { .. } | ChangeStage::Returning(_) | ChangeStage::Returned { .. }))),
            ) => Ok(()),
            Some((Work::MachineAddition(_), _)) => record.withdraw(reason.to_owned(), additions::undo),
            Some((Work::MachineChange(_), _)) => record.withdraw(reason.to_owned(), undo),
            _ => {
                resume_nothing(record);
                Ok(())
            }
        });
        let withdrawn = withdrawing.await?;
        withdrawn.map_err(|fault| refused(&machine.id, format_args!("cannot return now, as {fault}")))
    };
    operator.claimed(run, Scope::write([&address]), format_args!("return {}", machine.id), withdrawing).await?;
    proceed(run, operator, machine, None, patience).await
}

pub(super) fn wish(record: &mut Record<Infrastructure>, machine: &Machine, is_there: bool, wanted: Wanted) -> Result<Vacancy, DeploymentError> {
    let waiting = |reason: &str| Ok(Vacancy::Waiting { reason: reason.to_owned() });
    let begin = |record: &mut Record<Infrastructure>, work: Work| record.intend(&operation(machine), Action::Run, work, None, None).map(drop).map_err(|open| refused(&machine.id, open));
    match (wanted, record.open().map(|request| (&request.work, request.receipt.as_ref(), request.withdrawal.is_some()))) {
        (Wanted::Member, None) if is_there => resume_nothing(record),
        (Wanted::Gone, None) if !is_there => (),
        (Wanted::Member, None) => begin(record, MachineAddition::Capacity.into())?,
        (Wanted::Gone, None) => begin(record, MachineChange::Retirement.into())?,
        (Wanted::Member, Some((Work::MachineAddition(_), _, true) | (_, Some(Receipt::MachineAddition(AdditionStage::Removing { .. }) | Receipt::MachineChange(ChangeStage::Retiring)), _))) =>
            return waiting("its server is being given back"),
        (Wanted::Gone, Some((Work::MachineChange(MachineChange::Retirement), _, true) | (_, Some(Receipt::MachineChange(ChangeStage::Returning(_) | ChangeStage::Returned { .. })), _))) =>
            return waiting("it is on its way back"),
        (Wanted::Member, Some((Work::MachineChange(MachineChange::Retirement), None, _))) | (Wanted::Gone, Some((Work::MachineAddition(_), None, _))) =>
            record.reject("it was taken back before it began".to_owned()),
        (Wanted::Member, Some((Work::MachineChange(MachineChange::Retirement), Some(Receipt::MachineChange(ChangeStage::Draining | ChangeStage::Drained)), false))) =>
            record.withdraw("the machine is needed again".to_owned(), undo).map_err(|fault| refused(&machine.id, fault))?,
        (Wanted::Gone, Some((Work::MachineAddition(_), Some(Receipt::MachineAddition(AdditionStage::Ordering)), false))) =>
            record.withdraw("nothing needs the machine any more".to_owned(), additions::undo).map_err(|fault| refused(&machine.id, fault))?,
        (Wanted::Gone, Some((Work::MachineAddition(_), Some(Receipt::MachineAddition(AdditionStage::Placing)), _))) => {
            record.complete(Outputs::default());
            begin(record, MachineChange::Retirement.into())?;
        }
        (Wanted::Member, Some((Work::MachineAddition(_) | Work::MachineChange(_), ..))) | (Wanted::Gone, Some((Work::MachineAddition(_) | Work::MachineChange(MachineChange::Retirement), ..))) => (),
        (_, Some(_)) => return waiting("another change of it is open"),
    }
    Ok(Vacancy::Ready)
}

fn resume_nothing(record: &mut Record<Infrastructure>) {
    let resuming = record.current.iter_mut().chain(&mut record.latest).filter_map(|request| if let Work::MachineLoss(loss) = &mut request.work { Some(loss) } else { None });
    resuming.for_each(|loss| loss.resumes = None);
}
