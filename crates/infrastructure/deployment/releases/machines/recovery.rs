use core::fmt;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use zirbana::environment::Environment;
use zirbana::machine::upkeep::AutomaticRecovery;
use zirbana::machine::{Capacity, Machine};
use zirbana::reference::{Address, Id, Kind};
use zirbana_compute::fencing::Halted;
use zirbana_compute::health::Health;
use zirbana_compute::machines::{Change, Power, PowerState};
use zirbana_monitoring::contact::{Contact, StoreTime};
use zirbana_monitoring::loss::{Loss, judge};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Undo};
use zirbana_provisioning::record::Record;

use super::{Lifecycle, PAUSE, awaiting, barred, limit, local, operation, proceed, server, waiting};
use crate::DeploymentError;
use crate::clusters;
use crate::continuity::recovery::withdraw_for;
use crate::continuity::{failover, lost_machine, refused};
use crate::host::Run;
use crate::machines::fencing::{FenceError, fence, lift};
use crate::machines::servers::{self, is_ordered};
use crate::observation::{Contacts, contacts};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Confirmation, Evidence, Vacancy};
use crate::state::volumes::VolumeEntry;
use crate::state::work::lifecycle::{ChangeStage, LossStage, MachineChange, MachineLoss, Return};
use crate::state::work::{Infrastructure, Receipt, Work};

// --- [VALUES] --------------------------------------------------------------------------

const UNORDERED: &str = "its definition orders no server";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STAGES]

impl Lifecycle<'_> {
    pub(super) async fn recover(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, loss: &MachineLoss) -> Result<Outputs<Infrastructure>, DeploymentError> {
        step.proceed(LossStage::Fencing, async |step, stage| self.resolve(step, loss, stage).await, |_, _| Undo::Irreversible).await
    }

    async fn resolve(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, loss: &MachineLoss, stage: LossStage) -> Result<Next<LossStage, Outputs<Infrastructure>>, DeploymentError> {
        let state = self.claim.current().await?;
        let is_away = matches!(stage, LossStage::Fencing | LossStage::Starting { .. } | LossStage::Reserving { .. });
        if is_away && self.answers(&state).await {
            lost_machine::withdraw(self.run, self.operator, self.claim, step.request.id).await?;
            return Ok(self.widened(LossStage::Returning { since: Timestamp::now() }));
        }
        let is_starting = matches!(stage, LossStage::Starting { .. });
        let before = OptionFuture::from(is_starting.then(|| self.blocked())).await.flatten();
        let (state, advanced) = (self.claim.current().await?, CancellationToken::new());
        let advancing = async {
            let next = Box::pin(self.go_on(step, (&state, loss), stage)).await;
            advanced.cancel();
            next
        };
        let relieving = async {
            let mut blocked = if is_starting { before } else { self.blocked().await };
            while advanced.run_until_cancelled(sleep(PAUSE)).await.is_some() {
                blocked = self.blocked().await;
            }
            blocked
        };
        let (next, blocked) = tokio::join!(advancing, OptionFuture::from(is_away.then(|| Box::pin(relieving))));
        match (next, blocked.flatten()) {
            (Ok(Next::Wait { stage, until, reason }), Some(blocked)) => Ok(Next::Wait { stage, until, reason: format!("{reason}. Its copies do not all run elsewhere: {blocked}") }),
            (next, _) => next,
        }
    }

    async fn blocked(&self) -> Option<String> {
        let leaving = tokio::join!(clusters::give_up(self.operator, self.claim, self.machine), self.relieve());
        let blocked = match DeploymentError::collected(<[_; 2]>::from(leaving)).map(|leaving| leaving.into_iter().collect()) {
            Ok(Vacancy::Ready) => None,
            Ok(Vacancy::Waiting { reason }) => Some(reason),
            Err(failure) => Some(Report::new(failure).to_string()),
        };
        blocked.inspect(|reason| tracing::warn!(machine = %self.machine.id, reason, "copies of a lost machine do not all run elsewhere yet"))
    }

    async fn go_on(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        (state, loss): (&Snapshot, &MachineLoss),
        stage: LossStage,
    ) -> Result<Next<LossStage, Outputs<Infrastructure>>, DeploymentError> {
        match stage {
            LossStage::Fencing => {
                let fenced = fence(self.operator, self.claim, self.claim, self.name(), &BTreeSet::new(), limit(self.machine)).await;
                let state = self.claim.current().await?;
                match (fenced, &loss.abandons) {
                    (Ok(_), _) if failover::is_awaited(&state, self.environment, &self.machine.id) => Ok(waiting(LossStage::Fencing, "another member takes over the databases that wrote there")),
                    (Ok(_), Some(abandoned)) => Ok(self.widened(LossStage::Reserving { abandoned: abandoned.clone() })),
                    (Ok(_), None) => Ok(Next::Stage(LossStage::Starting { since: Timestamp::now() })),
                    (Err(unproven @ FenceError::Unproven { .. }), _) => {
                        let admitted = match self.operator.connections(self.environment).shut_out(self.claim, self.machine).await {
                            Ok(true) => String::new(),
                            Ok(false) => ". Its mesh still admits it, as nothing else could bring it back".to_owned(),
                            Err(failure) => format!(". It did not leave its mesh: {}", Report::new(failure)),
                        };
                        Ok(awaiting(LossStage::Fencing, format_args!("{unproven}{admitted}")))
                    }
                    (Err(FenceError::Failed(failure)), _) => Err(failure),
                }
            }
            LossStage::Starting { since } => {
                let (started, withdrawn) = (self.start(step, state, since).await, withdraw_for(self.run, self.operator, self.machine).await);
                started.and_then(|next| withdrawn.map(|_| next))
            }
            LossStage::Reserving { abandoned } => {
                let obstacle = if is_ordered(self.machine) { self.obstacle(state).await? } else { Some(UNORDERED.to_owned()) };
                match (obstacle, server(state, self.machine).cloned()) {
                    (Some(obstacle), _) => Ok(awaiting(LossStage::Reserving { abandoned }, obstacle)),
                    (None, None) => Ok(awaiting(LossStage::Reserving { abandoned }, "no server of it is recorded")),
                    (None, Some(former)) => match withdraw_for(self.run, self.operator, self.machine).await? {
                        Vacancy::Waiting { reason } => Ok(waiting(LossStage::Reserving { abandoned }, reason)),
                        Vacancy::Ready => {
                            lost_machine::reserve(self.run, self.operator, self.claim, &self.machine.id, &abandoned, step.request.id).await?;
                            Ok(Next::Stage(LossStage::Replacing { former }))
                        }
                    },
                }
            }
            LossStage::Replacing { former } => {
                self.replace(step, &former).await?;
                Ok(Next::Stage(LossStage::Returning { since: Timestamp::now() }))
            }
            LossStage::Returning { since } => Ok(match self.restore(&BTreeSet::new()).await? {
                Err(reason) => waiting(LossStage::Returning { since }, reason),
                Ok(down) if state.takes_work_again(&self.machine.id) => Next::Stage(LossStage::Returned { checked: Timestamp::now(), down }),
                Ok(_) => Next::Complete(Outputs::default()),
            }),
            LossStage::Returned { checked, down } => self.admit((checked, down), &BTreeSet::new(), |checked, down| LossStage::Returned { checked, down }).await,
        }
    }

    async fn start(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot, since: Timestamp) -> Result<Next<LossStage, Outputs<Infrastructure>>, DeploymentError> {
        let stage = LossStage::Starting { since };
        let Some(server) = server(state, self.machine).filter(|server| server.owner.is_some()) else { return Ok(awaiting(stage, "its server belongs to somebody else, who alone can start it")) };
        if let Some((writer, _)) = barred(state.condition(self.name())).find(|(_, evidence)| !matches!(evidence, Evidence::Excluded { .. })) {
            return Ok(self.remedy(state, stage, format_args!("{writer} went on elsewhere and would write here again after a start")));
        }
        let mut leaving = state.condition(self.name()).into_iter().flat_map(|condition| condition.fences.keys()).filter_map(|writer| state.volumes.named_at(writer)).map(VolumeEntry::from);
        if let Some(volume) = leaving.find(|volume| volume.machine() == Some(self.name())) {
            return Ok(waiting(LossStage::Starting { since: Timestamp::now() }, format_args!("{} leaves it first", volume.owner())));
        }
        let account = self.operator.connections(self.environment).accounts(self.machine).await?.compute(&self.machine.capacity, Some(&server.identity.id)).await?;
        let machines = account.machines();
        let is_overdue = Duration::try_from(Timestamp::now().duration_since(since)).is_ok_and(|elapsed| elapsed > limit(self.machine));
        match servers::current(machines, server).await?.map(|current| current.observed.power) {
            None => Ok(self.remedy(state, stage, "its supplier no longer has it")),
            Some(_) if is_overdue => Ok(self.remedy(state, stage, format_args!("it does not answer since its start at {since}"))),
            Some(PowerState::Running | PowerState::Starting) => Ok(waiting(stage, "it starts")),
            Some(PowerState::Paused | PowerState::Stopping | PowerState::ShutDown | PowerState::Stopped | PowerState::Suspended | PowerState::Deleting | PowerState::Deleted | PowerState::Unknown) => {
                lift(self.claim, self.name(), &BTreeSet::from([Address::from(&self.machine.id)])).await?;
                step.change(machines, server, Change::Power(Power::On), None).await?;
                Ok(waiting(stage, "it starts"))
            }
        }
    }

    fn remedy(&self, state: &Snapshot, stage: LossStage, finding: impl fmt::Display) -> Next<LossStage, Outputs<Infrastructure>> {
        let local = local(state, self.name());
        let review = || format!("Review `zirbana machine replace {} {}`", self.environment.id.name(), self.machine.id);
        let refusal = match (self.environment.recovery.automatic(), &self.machine.capacity) {
            _ if !is_ordered(self.machine) => Some(UNORDERED.to_owned()),
            (None | Some(AutomaticRecovery { replace: false, .. }), _) => Some(format!("`recovery` leaves its replacement to you. {}", review())),
            (_, Capacity::Hostinger(_)) => Some(format!("a new server is paid for a whole term. {}", review())),
            _ if !local.is_empty() => Some(format!("it holds {}, which only an archive can bring back. {}", local.iter().format(", "), review())),
            _ => None,
        };
        match refusal {
            Some(refusal) => awaiting(stage, format_args!("{finding}, and {refusal}")),
            None => self.widened(LossStage::Reserving { abandoned: BTreeSet::new() }),
        }
    }
}

// --- [REPLACEMENT]

pub(crate) fn require_replaceable(state: &Snapshot, machine: &Machine, is_planned: bool) -> Result<(), DeploymentError> {
    let local = local(state, machine.id.name());
    is_ordered(machine).ok_or_else(|| refused(&machine.id, UNORDERED))?;
    let is_kept = (is_planned || matches!(state.availability(machine), Availability::Off { .. })) && !local.is_empty();
    if is_kept { Err(refused(&machine.id, format_args!("is not lost and holds {}. Move that to another machine first", local.iter().format(", ")))) } else { Ok(()) }
}

pub(crate) async fn is_planned(operator: &Operator<'_>, environment: &Environment, state: &Snapshot, machine: &Machine) -> Result<bool, DeploymentError> {
    Ok(match state.record(&operation(machine)).and_then(Record::open).map(|request| &request.work) {
        None | Some(Work::MachineChange(MachineChange::Drain { .. })) => confirmed(operator, environment, state, machine).await?.is_none(),
        Some(work) => *work == Work::from(MachineChange::Replacement),
    })
}

pub(crate) async fn replace(run: &Run, operator: &Operator<'_>, machine: &Machine, abandoned: &BTreeSet<Address>, patience: Option<Duration>) -> Result<(), DeploymentError> {
    let state = operator.state().await?;
    let open = state.record(&operation(machine)).and_then(Record::open).map(|request| (&request.work, request.receipt.as_ref()));
    let work = match open {
        None | Some((Work::MachineChange(MachineChange::Drain { .. }), _)) => {
            let gone = OptionFuture::from(operator.environment.map(|named| confirmed(operator, named, &state, machine))).await.transpose()?.flatten();
            require_replaceable(&state, machine, gone.is_none())?;
            Some(gone.map_or_else(
                || MachineChange::Replacement.into(),
                |reason| MachineLoss { since: Timestamp::now(), confirmation: Confirmation::Supplier { reason }, abandons: Some(abandoned.clone()), resumes: None }.into(),
            ))
        }
        Some((Work::MachineLoss(loss), None | Some(Receipt::MachineLoss(LossStage::Fencing | LossStage::Starting { .. } | LossStage::Reserving { .. })))) =>
            Some(MachineLoss { abandons: Some(abandoned.clone()), ..loss.clone() }.into()),
        Some((Work::MachineChange(MachineChange::Replacement), Some(Receipt::MachineChange(ChangeStage::Drained)))) => Some(MachineChange::Replacement.into()),
        Some((Work::MachineChange(MachineChange::Replacement), _) | (_, Some(Receipt::MachineLoss(LossStage::Replacing { .. })))) => None,
        Some(_) => return Err(refused(&machine.id, "is in the middle of another change. `zirbana machine status` shows it")),
    };
    proceed(run, operator, machine, work, patience).await
}

// --- [VERDICTS]

pub(super) async fn losses(
    operator: &Operator<'_>,
    environment: &Environment,
    state: &Snapshot,
    recovery: &AutomaticRecovery,
) -> Result<BTreeMap<Id<{ Kind::Machine }>, MachineLoss>, DeploymentError> {
    let Contacts { roster, machines: contacts, routes } = contacts(operator, environment).await?;
    let now = roster.at;
    let is_serving = |machine: &Id<{ Kind::Machine }>| routes.iter().any(|(route, contact)| matches!(contact, Contact::Reachable { .. }) && Address::from(machine).contains(route));
    let contacts = contacts.into_iter().map(|(machine, contact)| {
        let returning = returning(state, &machine);
        (machine, dated(contact, returning))
    });
    let contacts = contacts.collect::<BTreeMap<_, _>>();
    let is_overdue =
        |machine: &Machine| matches!(contacts.get(&machine.id), Some(Contact::Silent { since, .. }) if Duration::try_from(now.0.duration_since(since.0)).is_ok_and(|silence| silence > limit(machine)));
    let in_service = |machine: &&Machine| {
        let is_judged = match state.record(&operation(machine)).and_then(Record::open).and_then(|request| request.receipt.as_ref()) {
            None
            | Some(
                Receipt::MachineLoss(LossStage::Returning { .. } | LossStage::Returned { .. })
                | Receipt::MachineChange(
                    ChangeStage::Ordering { .. }
                    | ChangeStage::Starting { .. }
                    | ChangeStage::Moving { .. }
                    | ChangeStage::Dismissing { .. }
                    | ChangeStage::Draining
                    | ChangeStage::Returning(_)
                    | ChangeStage::Returned { .. },
                ),
            ) => true,
            Some(Receipt::MachineChange(ChangeStage::Updating { .. } | ChangeStage::Resizing)) => is_overdue(machine),
            Some(_) => false,
        };
        is_judged && state.availability(machine).retains_work() && contacts.get(&machine.id).is_some_and(|contact| !matches!(contact, Contact::Reachable { .. }))
    };
    let confirming = stream::iter(environment.machines.iter().filter(in_service)).map(async |machine| {
        let reason = confirmed(operator, environment, state, machine).await.unwrap_or_else(|error| {
            tracing::warn!(machine = %machine.id, error = %Report::new(error), "the supplier of a silent machine did not say how it is");
            None
        });
        (machine.id.clone(), reason)
    });
    let (confirmed, silent): (BTreeMap<_, _>, Vec<_>) = confirming.buffer_unordered(operator.parallel.get()).collect::<Vec<_>>().await.into_iter().partition_map(|(machine, reason)| match reason {
        Some(reason) => Either::Left((machine, MachineLoss { since: now.0, confirmation: Confirmation::Supplier { reason }, abandons: None, resumes: None })),
        None => Either::Right(machine),
    });
    let silent = silent.into_iter().filter_map(|machine| contacts.get_key_value(&machine)).map(|(machine, contact)| (machine.clone(), contact.clone())).collect();
    let judged = judge(is_serving, recovery.after.into(), &silent, now);
    let observed = judged.into_iter().filter_map(|(machine, verdict)| match verdict {
        Ok(Loss { since, observers, of }) => Some((machine, MachineLoss { since, confirmation: Confirmation::Observers { observers, of }, abandons: None, resumes: None })),
        Err(doubt) => {
            tracing::info!(%machine, %doubt, "a silent machine is not taken for lost");
            None
        }
    });
    Ok(observed.chain(confirmed).collect())
}

pub(crate) async fn confirmed(operator: &Operator<'_>, environment: &Environment, state: &Snapshot, machine: &Machine) -> Result<Option<String>, DeploymentError> {
    let Some(server) = server(state, machine) else { return Ok(None) };
    let account = operator.connections(environment).accounts(machine).await?.compute(&machine.capacity, Some(&server.identity.id)).await?;
    if let Some(halted) = Halted::read(account.machines(), server).await? {
        return Ok(Some(halted.to_string()));
    }
    let health = match account.machines().recorded(server).await? {
        Some(observed) => account.compute().health(&observed).await?.host,
        None => Health::Unreported,
    };
    Ok(match health {
        Health::Impaired { reason, .. } => Some(reason.unwrap_or_else(|| format!("the host of server {} is impaired", server.identity.id))),
        Health::Unreported | Health::Undetermined | Health::Healthy => None,
    })
}

// --- [RECORDS]

fn returning(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<Timestamp> {
    match state.record(&Address::from(machine).operation())?.open()?.receipt.as_ref()? {
        Receipt::MachineLoss(LossStage::Returning { since }) | Receipt::MachineChange(ChangeStage::Returning(Return { since, .. })) => Some(*since),
        _ => None,
    }
}

fn dated(contact: Contact<Id<{ Kind::Machine }>, Id<{ Kind::Machine }>>, returning: Option<Timestamp>) -> Contact<Id<{ Kind::Machine }>, Id<{ Kind::Machine }>> {
    match (contact, returning) {
        (Contact::Silent { since, observers, of }, Some(returning)) => Contact::Silent { since: since.max(StoreTime(returning)), observers, of },
        (contact, _) => contact,
    }
}
