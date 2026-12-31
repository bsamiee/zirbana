use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use itertools::chain;
use jiff::Timestamp;
use tokio::time::{Instant, sleep, timeout};
use zirbana::environment::Environment;
use zirbana::hosting::{self, Standbys};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::ProjectClient;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, Divergence, OfflineServer, Promoted};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::replication::{self, Contact, Election, ElectionError, Former, LastPosition, Member, MemberName, Nonvoter, Quorum, Role, Standby};
use zirbana_postgres::statistics::{Sample, WalReceiverStatus};
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Obstacle, Undo, Until};
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use self::messages::Messages;
use self::reports::Diverged;
use crate::changes::execution::Executor;
use crate::errors::refused;
use crate::machines::fencing::{self, FenceError};
use crate::operator::{Claimed, Operator};
use crate::services::ServiceTarget;
use crate::services::members::Attendance;
use crate::state::availability::Vacancy;
use crate::state::record::MemberRecord;
use crate::state::replication::{Replication, ReplicationClaim};
use crate::state::work::failover::{Cause, Takeover, TakeoverStage};
use crate::state::work::lifecycle::MachineStage;
use crate::state::work::steps::operation_timeout;
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub mod messages;
pub mod reports;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(5);

const SILENCE: Duration = Duration::from_secs(10);

const PATIENCE: Duration = Duration::from_mins(1);

const SETTLING: Duration = Duration::from_mins(3);

const REJOINING: Duration = Duration::from_mins(10);

const UNREADY: &str = "no standby follows the writer closely enough to take over";

// --- [TYPES] ---------------------------------------------------------------------------

type Turn = Next<TakeoverStage, ()>;

struct FencedWriter<'claim> {
    member: MemberName,
    fence: fencing::Fence<'claim>,
}

impl replication::Fence for FencedWriter<'_> {
    fn member(&self) -> &MemberName { &self.member }
}

// --- [MEMBERS]

struct MemberServer<'state> {
    on: &'state Id<{ Kind::Machine }>,
    stored: MemberRecord<'state>,
    docker: Result<ProjectClient, DeploymentError>,
}

impl MemberServer<'_> {
    fn target(&self) -> Result<ServiceTarget<'_>, DeploymentError> {
        let docker = self.docker.as_ref().map_err(|unreached| DeploymentError::reported(FailureClass::Unavailable, Report::new(unreached).to_string()))?;
        Ok(ServiceTarget { docker, stored: self.stored })
    }

    async fn sample<T: Sample>(&self) -> Result<T, DeploymentError> {
        const ANSWER: Duration = Duration::from_secs(5);
        let target = self.target()?;
        let container = target.container();
        let sampling = timeout(ANSWER, docker::sample::<T>(target.docker, &container));
        Ok(sampling.await.map_err(|_| DeploymentError::reported(FailureClass::Unavailable, format!("does not answer within {ANSWER:?}")))??)
    }
}

impl<'state> MemberRecord<'state> {
    fn address(self) -> Address { self.instance.address(self.name) }

    fn slot(self) -> Option<MemberName> { self.member.slot.as_deref()?.parse().ok() }

    fn writes(self, state: &Snapshot) -> bool { state.writer(self.name).is_ok_and(|writer| writer.machine == self.machine) }

    fn is_fenced(self, state: &Snapshot) -> bool { self.machine.is_some_and(|on| state.condition(on.name()).is_some_and(|condition| condition.fences.contains_key(&place(&self.address(), on)))) }

    fn is_apart(self, state: &Snapshot) -> bool { self.is_fenced(state) && !self.writes(state) }

    fn followers(self, state: &'state Snapshot) -> impl Iterator<Item = Self> {
        let others = state.services.members(self.name).filter(move |other| other.machine != self.machine && other.member.slot.is_some());
        others.filter(|other| other.machine.is_some_and(|on| state.retains_work(on.name())))
    }
}

// --- [PROCEDURE]

#[derive(derive_more::Deref)]
struct Failover<'run> {
    #[deref]
    claimed: Claimed<'run>,
    holding: &'run Claim,
    instance: &'run Address,
    name: Name,
}

impl<'run> Failover<'run> {
    fn new(claimed: Claimed<'run>, holding: &'run Claim, instance: &'run Address) -> Result<Self, DeploymentError> {
        let name = claimed.state().services.server(instance).map(|(name, _)| name.clone());
        Ok(Self { claimed, holding, instance, name: name.ok_or_else(|| refused(instance, "is not recorded any more"))? })
    }

    async fn perform(&self, work: Option<Takeover>, patience: Option<Duration>) -> Result<(), DeploymentError> {
        let address = self.instance.operation();
        let state = self.holding.state();
        let record = state.record(&address);
        let change = match (record.and_then(Record::open), work) {
            (None, None) => return Ok(()),
            (Some(open), Some(work)) if open.work_of::<Takeover>().is_some_and(|open| open.former == work.former) => {
                let amending = self.holding.record(&address, |record| record.amend(work).map(|open| open.resumed(address.clone())));
                amending.await?.map_err(|fault| refused(self.instance, format!("cannot go on with its failover, as {fault}")))?
            }
            (Some(open), _) => open.resumed(address.clone()),
            (None, Some(work)) => Change { address: address.clone(), action: Action::Run, reason: Reason::Requested, work: work.into(), basis: record.and_then(Record::basis), supersedes: true, .. },
        };
        let executor = Executor { claimed: Claimed::new(self, self.holding), patience, .. };
        let performing = executor.perform(change, async |step| {
            let work = step.change.work_of::<Takeover>().cloned().ok_or_else(|| refused(self.instance, "has a record of another kind where its failover stands"))?;
            let since = step.request.at;
            step.proceed(TakeoverStage::Fencing, async |_, stage| Box::pin(self.advance(&work, since, stage)).await, |_, _| Undo::Irreversible).await?;
            Ok(Outputs::default())
        });
        performing.await.map(drop)
    }

    // --- [STAGES]

    async fn advance(&self, work: &Takeover, since: Timestamp, stage: TakeoverStage) -> Result<Turn, DeploymentError> {
        let state = self.claim.current().await?;
        let is_back = work.cause == Cause::MachineLoss && !state.is_down(work.former.name());
        let fence = async || self.fence(&state, &work.former, SILENCE).await;
        let advancing = async {
            match (stage.clone(), &work.cause) {
                (TakeoverStage::Fencing | TakeoverStage::Electing { .. }, _) if is_back => Ok(Next::Stage(TakeoverStage::Returning { reason: format!("{} is back in service", work.former) })),
                (TakeoverStage::Fencing, Cause::Switchover { .. }) => Ok(self.hand_over(&state, work).await?),
                (TakeoverStage::Fencing, Cause::MachineLoss | Cause::Failure) => {
                    fence().await?;
                    let heard = LastPosition::latest(self.answers(&state, work).await.iter().flatten().filter_map(LastPosition::heard_by));
                    heard.map(|last| Next::Stage(TakeoverStage::Electing { last })).ok_or_else(|| waiting("no standby that answers knows how far the writer had come"))
                }
                (TakeoverStage::Electing { last }, _) => self.elect(&state, work, &fence().await?, since, last).await,
                (TakeoverStage::Promoting { election, last }, _) => self.promote(&state, work, &fence().await?, &election, last).await,
                (TakeoverStage::Settling, _) => Ok(self.settle(&state, &work.former).await?),
                (TakeoverStage::Returning { reason }, _) => Ok(self.give_back(&state, &work.former, reason).await?),
            }
        };
        advancing.await.or_else(|obstacle: Obstacle<DeploymentError>| obstacle.at(stage))
    }

    async fn hand_over(&self, state: &Snapshot, work: &Takeover) -> Result<Turn, DeploymentError> {
        let (writer, limit) = (state.services.member(&self.name, Some(work.former.name()))?, operation_timeout(&Address::from(&work.former)));
        let docker = self.docker(self.require(&work.former)?, state).await?;
        let halted = if writer.is_fenced(state) {
            self.fence(state, &work.former, limit).await
        } else {
            if !self.has_successor(state, work).await {
                return Ok(Next::Undone { reason: UNREADY.to_owned() });
            }
            let server = ServiceTarget { docker: &docker, stored: writer }.postgres()?;
            let draining = server.with_poolers_drained(PATIENCE, async |undrained| {
                if undrained.transactions > 0 || !undrained.routers.is_empty() {
                    tracing::warn!(instance = %self.instance, ?undrained, "stops with open transactions");
                }
                Ok::<_, DeploymentError>(self.fence(state, &work.former, limit).await)
            });
            Box::pin(draining).await?
        };
        let checkpoint = async {
            let attendance = self.attendance(&docker).await?.ok_or_else(|| refused(self.instance, "has no duty installed there that attends it"))?;
            Ok::<_, DeploymentError>(attendance.server.shutdown_checkpoint(&docker, PATIENCE).await?)
        };
        let ended = match halted {
            Ok(_) => checkpoint.await.map_err(|failure| Report::new(failure).to_string()),
            Err(Obstacle::Wait { reason, .. }) => Err(reason),
            Err(Obstacle::Failure(failure)) => return Err(failure),
        };
        Ok(Next::Stage(ended.map_or_else(|reason| TakeoverStage::Returning { reason }, |checkpoint| TakeoverStage::Electing { last: checkpoint })))
    }

    async fn elect(&self, state: &Snapshot, work: &Takeover, writer: &FencedWriter<'_>, since: Timestamp, last: LastPosition) -> Result<Turn, Obstacle<DeploymentError>> {
        let replication = state.replication(&self.name).ok_or_else(|| refused(self.instance, "has no record of who writes"))?;
        let others = self.others(state, work).await;
        let ask = async || -> BTreeMap<MemberName, Result<Member, DeploymentError>> {
            let named = others.iter().filter_map(|server| Some((server.stored.slot()?, server)));
            join_all(named.map(async |(name, server)| (name, server.sample().await))).await.into_iter().collect()
        };
        let ancestors = replication.failovers.iter().map(|failover| (failover.divergence.timeline, failover.divergence.lsn)).collect();
        let former = Former { last, quorum: replication.quorum.as_ref(), ancestors: &ancestors };
        let is_early = !matches!(work.cause, Cause::Switchover { .. }) && elapsed(since, Timestamp::now()) < SETTLING;
        let is_repeated = |refusal: &ElectionError| matches!(refusal, ElectionError::Held(_) | ElectionError::Outdated { .. }) || is_early && refusal.is_transient();
        match Election::hold(writer, former, work.max_lag, PATIENCE, ask).await {
            Ok(election) => Ok(Next::Stage(TakeoverStage::Promoting { election: Box::new(election), last })),
            Err(PostgresError::Election(refusal)) if is_repeated(&refusal) => Err(waiting(refusal)),
            Err(PostgresError::Election(refusal)) => Ok(Next::Stage(TakeoverStage::Returning { reason: refusal.to_string() })),
            Err(failure) => Err(DeploymentError::from(failure).into()),
        }
    }

    async fn promote(&self, state: &Snapshot, work: &Takeover, writer: &FencedWriter<'_>, election: &Election, last: LastPosition) -> Result<Turn, Obstacle<DeploymentError>> {
        let elected = state.services.members(&self.name).find(|server| server.slot().as_ref() == Some(election.member()));
        let elected = elected.and_then(|server| Some((server, server.machine?)));
        let (elected, on) = elected.ok_or_else(|| refused(self.instance, format!("no longer has the member `{}` that was elected", election.member())))?;
        let promoting = async {
            let docker = self.holding.fenced(self.docker(self.require(on)?, state).await?);
            let server = ServiceTarget { docker: &docker, stored: elected }.postgres()?;
            Ok::<_, DeploymentError>(server.promote(election, writer, &state.valid_logins(&self.name)?, PATIENCE).await)
        };
        let Promoted { promotion, logins } = match promoting.await? {
            Ok(promoted) => promoted,
            Err(PostgresError::Election(ElectionError::Outdated { .. })) => return Ok(Next::Stage(TakeoverStage::Electing { last })),
            Err(PostgresError::Election(refusal)) => return Err(waiting(refusal)),
            Err(failure) => return Err(DeploymentError::from(failure).into()),
        };
        logins
            .err()
            .into_iter()
            .for_each(|failure| tracing::warn!(instance = %self.instance, error = %Report::new(failure), "not all logins are back on the new writer. The next `apply` issues them again"));
        let recording = self.holding.replicating([self.instance], async |replicating| Ok(replicating.promote(self.instance, on, (&promotion, &writer.fence.evidence)).await?));
        recording.await?;
        tracing::info!(instance = %self.instance, machine = %on, loss = %promotion.loss, "writes in place of {}", work.former);
        let settling = async { self.settle_restores(self.require(on)?).await };
        let unsettled = match settling.await {
            Ok(Vacancy::Ready) => None,
            Ok(Vacancy::Waiting { reason }) => Some(reason),
            Err(failure) => Some(Report::new(failure).to_string()),
        };
        unsettled.into_iter().for_each(|reason| tracing::warn!(instance = %self.instance, reason, "a restore that ended without the lost machine is not settled yet"));
        Ok(Next::Stage(TakeoverStage::Settling))
    }

    async fn settle(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>) -> Result<Turn, DeploymentError> {
        let retains = |machine: &&Id<{ Kind::Machine }>| state.retains_work(machine.name());
        let writer = state.writer(&self.name)?.machine.filter(retains);
        for machine in writer.into_iter().flat_map(|writer| [writer, former]).filter(retains) {
            let (declared, scope) = (self.require(machine)?, self.scope_of(state, machine));
            let converging = async |claimed: &Claimed<'_>| Box::pin(claimed.converge_machine(declared)).await;
            let converged = self.claimed.claimed_as_planned(scope, format_args!("follow the writer of {}", self.instance), converging).await;
            if let Err(failure) = converged.and_then(|outcome| DeploymentError::all(outcome.into_errors())) {
                let reason = format!("{machine} does not run the relays and archives of the server that writes now: {}", Report::new(failure));
                return Ok(Next::Wait { stage: TakeoverStage::Settling, until: Until::NextRun, reason });
            }
        }
        Ok(Next::Complete(()))
    }

    async fn give_back(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>, reason: String) -> Result<Turn, DeploymentError> {
        if state.retains_work(former.name()) {
            let docker = self.docker(self.require(former)?, state).await?;
            if let Some(attendance) = self.attendance(&docker).await? {
                attendance.resume(docker.host().machine.clone()).await?;
            }
        }
        self.lift_fences(former.name(), &BTreeSet::from([place(self.instance, former)])).await?;
        Ok(Next::Undone { reason })
    }

    // --- [MEMBERS]

    async fn attendance(&self, docker: &ProjectClient) -> Result<Option<Attendance>, DeploymentError> { Attendance::read(&docker.host().machine, &self.project, &self.name).await }

    async fn others<'state>(&self, state: &'state Snapshot, work: &Takeover) -> Vec<MemberServer<'state>> {
        let is_excluded = |on: &Id<{ Kind::Machine }>| matches!(&work.cause, Cause::Switchover { to: Some(to) } if to != on);
        self.member_servers(state, state.services.members(&self.name).filter(|server| server.machine.is_some_and(|on| *on != work.former && !is_excluded(on)))).await
    }

    async fn answers(&self, state: &Snapshot, work: &Takeover) -> Vec<Result<Member, DeploymentError>> {
        let others = self.others(state, work).await;
        join_all(others.iter().map(MemberServer::sample::<Member>)).await
    }

    async fn has_successor(&self, state: &Snapshot, work: &Takeover) -> bool {
        self.answers(state, work).await.iter().flatten().any(|member| matches!(member.role, Role::Standby(Standby { receiver: Some(WalReceiverStatus::Streaming), is_paused: false, .. })))
    }

    async fn fence(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>, within: Duration) -> Result<FencedWriter<'_>, Obstacle<DeploymentError>> {
        let writer = place(self.instance, former);
        let member = state.services.member(&self.name, Some(former.name())).ok().and_then(MemberRecord::slot).ok_or_else(|| refused(&writer, "is no member of a cluster"))?;
        match self.claimed.fence(self.holding, former.name(), &BTreeSet::from([writer]), within).await {
            Ok(fence) => Ok(FencedWriter { member, fence }),
            Err(unproven @ FenceError::Unproven { .. }) => Err(Obstacle::wait(Until::NextRun, unproven)),
            Err(FenceError::Failed(failure)) => Err(failure.into()),
        }
    }

    async fn stays_silent(&self, former: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let (state, end) = (self.claim.current().await?, Instant::now() + PATIENCE);
        let is_silent =
            async || state.replication(&self.name).is_some_and(|replication| replication.writer == *former) && self.silence(&state, &self.name).await.is_some_and(|silence| silence.is_failure());
        while is_silent().await {
            if Instant::now() >= end {
                return Ok(true);
            }
            sleep(PAUSE).await;
        }
        Ok(false)
    }

    // --- [DRAIN]

    async fn leave(&self, work: Takeover) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        match open(&state, self.instance) {
            Some(open) if open.former != work.former => {
                self.perform(None, Some(PATIENCE)).await?;
                Err(refused(self.instance, "has ended an earlier failover and moves next"))
            }
            Some(_) => self.perform(Some(work), Some(PATIENCE)).await,
            None => {
                self.has_successor(&state, &work).await.ok_or_else(|| refused(self.instance, UNREADY))?;
                self.perform(Some(work), Some(PATIENCE)).await
            }
        }
    }

    // --- [RETURN]

    async fn rejoin(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        let docker = self.claim.fenced(self.docker(machine, &state).await?);
        let writer = BTreeSet::from([place(self.instance, &machine.id)]);
        let Some(attendance) = self.attendance(&docker).await? else { return self.lift_fences(machine.id.name(), &writer).await };
        let member = &attendance.server.membership.name;
        let recorded = state.replication(&self.name).and_then(|replication| replication.quorum.as_ref());
        let quorum = recorded.map(|quorum| quorum.without(member));
        if let Some(quorum) = quorum.as_ref().filter(|quorum| recorded != Some(*quorum)) {
            self.holding.replicating([self.instance], async |replicating| Ok(replicating.record_quorum(self.instance, quorum.clone()).await?)).await?;
        }
        let nonvoter = Nonvoter::new(member, quorum.as_ref()).map_err(|error| DeploymentError::foreign(FailureClass::Refused, error))?;
        let inspect = async |divergence: &Divergence, server: OfflineServer<'_>| {
            let comparing = timeout(SETTLING, self.compare_messages(&state, &self.name, divergence, server)).await;
            let compared = comparing.unwrap_or_else(|_| Err(refused(self.instance, format!("its partners did not answer within {SETTLING:?}"))));
            let messages = compared.unwrap_or_else(|failure| vec![Messages::Unread { database: None, reason: Report::new(failure).to_string() }]);
            let Divergence { fork, end, commits, .. } = divergence;
            let diverged = Diverged { machine: machine.id.clone(), at: Timestamp::now(), fork: *fork, end: *end, commits: commits.clone(), messages };
            self.record_divergence(&self.name, diverged).await
        };
        attendance.server.join(&docker, nonvoter, REJOINING, inspect).await?;
        self.lift_fences(machine.id.name(), &writer).await?;
        attendance.resume(docker.host().machine.clone()).await
    }

    // --- [QUORUM]

    async fn enforce_quorum(&self) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        let (writer, recorded) = (state.writer(&self.name)?, state.replication(&self.name).and_then(|replication| replication.quorum.as_ref()));
        let machine = self.require(writer.machine.ok_or_else(|| refused(self.instance, "writes on no machine"))?)?;
        let docker = self.claim.fenced(self.docker(machine, &state).await?);
        let Some(attendance) = self.attendance(&docker).await? else { return Ok(()) };
        let (server, policy) = (ServiceTarget { docker: &docker, stored: writer }.postgres()?, attendance.server.membership.policy);
        let enforcing = async |replicating: ReplicationClaim<'_>| {
            let record = async |quorum: &Quorum| Ok::<_, DeploymentError>(replicating.record_quorum(self.instance, quorum.clone()).await?);
            let enforcing = server.with_session(ADMINISTRATOR, async |connection| Ok::<_, PostgresError>(policy.enforce(recorded, connection, SILENCE, async |_: &str| Ok(()), record).await));
            enforcing.await?.map(drop)
        };
        self.claim.replicating([self.instance], enforcing).await
    }
}

// --- [DUTY]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Silence {
    pub since: Timestamp,
    pub at: Timestamp,
}

impl Silence {
    fn is_failure(&self) -> bool { elapsed(self.since, self.at) >= Duration::from_mins(2) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Due {
    Continuation { former: Id<{ Kind::Machine }> },
    Takeover(Takeover),
    Decision(String),
    Return(Id<{ Kind::Machine }>),
    Proof,
}

impl Due {
    pub fn of(state: &Snapshot, environment: &Environment, name: &Name, silence: Option<Silence>) -> Vec<Self> {
        let address = state.services.address(name);
        let (Some(replication), Some(standbys)) = (state.replication(name), standbys(environment, &address)) else { return Vec::new() };
        let open = open(state, &address).map(|open| Self::Continuation { former: open.former.clone() });
        let is_settling = state.record(&address.operation()).and_then(Record::stage::<TakeoverStage>) == Some(TakeoverStage::Settling);
        if open.is_some() && !is_settling {
            return Vec::from_iter(open);
        }
        let former = &replication.writer;
        let loss = state.machine_operation(former.name()).filter(|_| state.is_lost(former.name()));
        let (cause, since, event) = match (&loss, silence.filter(Silence::is_failure)) {
            (Some(loss), _) => (Cause::MachineLoss, loss.request.at, format!("lost its writer on {former}")),
            (None, Some(Silence { since, .. })) => (Cause::Failure, since, format!("has not heard its writer on {former} since {since}")),
            (None, None) => {
                let is_active = |on: &&Id<{ Kind::Machine }>| environment.machines.iter().any(|machine| machine.id == **on && state.availability(machine).accepts_work());
                let returning = state.services.members(name).filter(|server| server.is_apart(state)).filter_map(|server| server.machine).find(is_active);
                return chain!(open, returning.cloned().map(Self::Return), is_unproven(replication, standbys).then_some(Self::Proof)).collect();
            }
        };
        let is_repeated = |silence: Silence| replication.failovers.last().is_some_and(|last| elapsed(last.at, silence.at) < Duration::from_hours(1));
        let next = match unattended(state, &address, standbys, since) {
            Ok(_) if loss.is_none() && silence.is_some_and(is_repeated) => Err("that server took over less than an hour before, so the next one may fail as well"),
            Ok(max_lag) => Ok(loss.is_none_or(|loss| loss.stage == Some(&MachineStage::Fencing)).then(|| Self::Takeover(Takeover { former: former.clone(), cause, max_lag }))),
            Err(reason) => Err(reason),
        };
        let choose = |reason: &str| Some(Self::Decision(format!("{event}, and {reason}. `zirbana database promote {} {name}` shows which standby can take over", environment.id.name())));
        chain!(open, next.unwrap_or_else(choose)).collect()
    }

    async fn perform(self, operator: &Operator<'_>, instance: &Address) -> Result<(), DeploymentError> {
        let replacing = format!("replace the writer of {instance}");
        match self {
            Self::Continuation { former } => operator.failing_over(instance, Some(&former), replacing, async |failover| failover.perform(None, Some(Duration::ZERO)).await).await,
            Self::Takeover(work) => {
                let former = work.former.clone();
                let taking_over = operator.failing_over(instance, Some(&former), replacing, async |failover| {
                    let is_failed = work.cause != Cause::Failure || failover.run.bounded(async || failover.stays_silent(&work.former).await).await?;
                    if is_failed { failover.perform(Some(work), Some(Duration::ZERO)).await } else { Ok(()) }
                });
                taking_over.await
            }
            Self::Decision(reason) => Err(refused(instance, reason)),
            Self::Return(former) => operator.rejoin_standby(instance, &former).await,
            Self::Proof => operator.failing_over(instance, None, format!("prove the quorum of {instance}"), async |failover| failover.enforce_quorum().await).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) async fn advance_failovers(&self) -> Result<(), DeploymentError> {
        let state = &self.state().await?;
        let turns = join_all(state.services.instances.keys().map(async |name| {
            let address = state.services.address(name);
            let mut failures = Vec::new();
            for due in Due::of(state, self.environment, name, self.silence(state, name).await) {
                failures.extend(due.perform(self, &address).await.err());
            }
            failures
        }));
        DeploymentError::all(turns.await.into_iter().flatten())
    }

    pub(crate) async fn promote(&self, instance: &Name, to: Option<Id<{ Kind::Machine }>>, max_lag: Option<u64>) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let address = state.services.address(instance);
        let work = match open(&state, &address) {
            Some(open) => Takeover { max_lag: max_lag.unwrap_or(open.max_lag), ..open.clone() },
            None => self.requested_takeover(&state, instance, to, max_lag).await?,
        };
        let former = work.former.clone();
        self.failing_over(&address, Some(&former), format!("replace the writer of {address}"), async |failover| failover.perform(Some(work), Some(REJOINING)).await).await?;
        let state = self.state().await?;
        let is_apart = state.services.member(instance, Some(former.name())).is_ok_and(|server| server.is_apart(&state));
        let rejoining = (is_apart && state.retains_work(former.name())).then(|| self.rejoin_standby(&address, &former));
        OptionFuture::from(rejoining).await.unwrap_or(Ok(()))
    }

    async fn requested_takeover(&self, state: &Snapshot, instance: &Name, to: Option<Id<{ Kind::Machine }>>, max_lag: Option<u64>) -> Result<Takeover, DeploymentError> {
        let (address, replication) = (state.services.address(instance), state.replication(instance).ok_or_else(|| super::refused(instance, "has no standby that could take over"))?);
        let former = &replication.writer;
        (to.as_ref() != Some(former)).ok_or_else(|| refused(&address, format!("writes on {former} already")))?;
        let writer = self.member_servers(state, state.writer(instance)).await.pop().ok_or_else(|| refused(&address, format!("has no record of its server on {former}")))?;
        let cause = match (writer.sample::<Member>().await, to) {
            (Ok(_), to) => Cause::Switchover { to },
            (Err(_), None) => Cause::Failure,
            (Err(silent), Some(_)) => return Err(silent.during("choose a machine. While the writer does not answer, the standby that has the most of its log takes over")),
        };
        let declared = standbys(self.environment, &address).and_then(automatic);
        Ok(Takeover { former: former.clone(), cause, max_lag: max_lag.or(declared).unwrap_or_default() })
    }

    async fn rejoin_standby(&self, instance: &Address, former: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let machine = self.require(former)?;
        self.failing_over(instance, Some(former), format!("let {instance} on {former} follow"), async |failover| failover.rejoin(machine).await).await
    }

    async fn failing_over(
        &self,
        instance: &Address,
        machine: Option<&Id<{ Kind::Machine }>>,
        command: impl fmt::Display,
        work: impl AsyncFnOnce(Failover<'_>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let scope = Scope::write(iter::once(instance.operation()).chain(machine.map(|machine| Address::from(machine).operation())));
        Box::pin(self.claimed(scope, command, async |claimed| work(Failover::new(*claimed, claimed.claim, instance)?).await)).await
    }

    // --- [MEMBERS]

    pub(crate) fn awaits_takeover(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool {
        let Some(loss) = state.machine_operation(machine.name()) else { return false };
        replaceable(state, machine.name()).any(|server| standbys(self.environment, &server.address()).is_some_and(|standbys| unattended(state, &server.address(), standbys, loss.request.at).is_ok()))
    }

    async fn member_servers<'state>(&self, state: &'state Snapshot, members: impl IntoIterator<Item = MemberRecord<'state>>) -> Vec<MemberServer<'state>> {
        let opening = members.into_iter().filter_map(|stored| Some((stored, stored.machine?))).map(async |(stored, on)| {
            let opened = timeout(SILENCE, async { self.docker(self.require(on)?, state).await }).await;
            let docker = opened.unwrap_or_else(|_| Err(DeploymentError::reported(FailureClass::Unavailable, format!("{on} does not answer within {SILENCE:?}"))));
            MemberServer { on, stored, docker }
        });
        join_all(opening).await
    }

    async fn silence(&self, state: &Snapshot, name: &Name) -> Option<Silence> {
        let writer = state.replication(name).and_then(|_| state.writer(name).ok())?;
        (writer.followers(state).next().is_some() && state.retains_work(writer.machine?.name())).then_some(())?;
        let server = self.member_servers(state, [writer]).await.pop()?;
        let target = server.target().ok()?;
        timeout(SILENCE, target.docker.container(&target.container())).await.ok()?.ok()?;
        if server.sample::<Member>().await.is_ok() {
            return None;
        }
        let followers = self.member_servers(state, writer.followers(state)).await;
        let contacts = join_all(followers.iter().map(async |follower| follower.sample::<Contact>().await.ok()?.silence())).await;
        let (youngest, at) = (contacts.into_iter().flatten().min()?, Timestamp::now());
        Some(Silence { since: at - youngest, at })
    }
}

impl Claimed<'_> {
    pub(crate) async fn vacate_databases(&self, machine: &Machine) -> Result<Vacancy, DeploymentError> {
        let state = self.run.bounded(async || Ok::<_, DeploymentError>(self.claim.with_current_writers().await?)).await?;
        let written = replaceable(&state, machine.id.name()).map(MemberRecord::address).collect::<Vec<_>>();
        let work = Takeover { former: machine.id.clone(), cause: Cause::Switchover { to: None }, max_lag: 0 };
        let leaving = written.iter().map(async |instance| self.failing_over_beside(machine, instance, async |failover| failover.leave(work.clone()).await).await);
        Ok(DeploymentError::collected(join_all(leaving).await)?.into_iter().collect())
    }

    pub(crate) async fn rejoin_databases(&self, machine: &Machine) -> Result<BTreeMap<Address, String>, DeploymentError> {
        let state = self.run.bounded(async || Ok::<_, DeploymentError>(self.claim.with_current_writers().await?)).await?;
        let apart = members_on(&state, machine.id.name()).filter(|server| server.is_apart(&state)).map(MemberRecord::address);
        let joining = apart.map(async |instance| {
            let joined = self.failing_over_beside(machine, &instance, async |failover| failover.rejoin(machine).await).await?;
            Ok(match joined {
                Vacancy::Ready => None,
                Vacancy::Waiting { reason } => Some((instance, format!("it does not follow the server that writes: {reason}"))),
            })
        });
        Ok(DeploymentError::collected(join_all(joining).await)?.into_iter().flatten().collect())
    }

    async fn failing_over_beside(&self, machine: &Machine, instance: &Address, work: impl AsyncFnOnce(Failover<'_>) -> Result<(), DeploymentError>) -> Result<Vacancy, DeploymentError> {
        let worked = Box::pin(self.beside([instance.operation()], async |holding| work(Failover::new(*self, holding.claim, instance)?).await)).await;
        let failed = |failure: DeploymentError| Vacancy::Waiting { reason: format!("{instance} on {}: {}", machine.id, Report::new(failure)) };
        Ok(DeploymentError::contained(worked)?.map_or_else(failed, |()| Vacancy::Ready))
    }
}

// --- [QUESTIONS]

fn standbys(environment: &Environment, instance: &Address) -> Option<Standbys> { environment.instances.iter().find(|declared| Address::from(&declared.id) == *instance)?.standbys }

fn automatic(standbys: Standbys) -> Option<u64> {
    match standbys.failover() {
        hosting::Failover::Manual => None,
        hosting::Failover::Lossless => Some(0),
        hosting::Failover::MaxLag(size) => Some(size.0.get()),
    }
}

fn open<'state>(state: &'state Snapshot, instance: &Address) -> Option<&'state Takeover> { state.record(&instance.operation())?.open()?.work_of::<Takeover>() }

fn is_unproven(replication: &Replication, standbys: Standbys) -> bool {
    let is_weaker = |quorum: &Quorum| quorum.timeline() != replication.timeline || quorum.policy().synchronous() < usize::from(standbys.synchronous);
    !replication.failovers.is_empty() && replication.quorum.as_ref().is_none_or(is_weaker)
}

fn elapsed(since: Timestamp, at: Timestamp) -> Duration { Duration::try_from(at.duration_since(since)).unwrap_or_default() }

fn unattended<'state>(state: &'state Snapshot, instance: &Address, standbys: Standbys, since: Timestamp) -> Result<u64, &'state str> {
    let ended = state.record(&instance.operation()).and_then(Record::last).and_then(|last| last.outcome.as_ref()).filter(|outcome| outcome.at >= since);
    ended.and_then(|outcome| outcome.result.as_ref().err()).map_or_else(|| automatic(standbys).ok_or("its `failover` leaves the choice to you"), |refusal| Err(refusal))
}

fn members_on<'state>(state: &'state Snapshot, machine: &Name) -> impl Iterator<Item = MemberRecord<'state>> {
    state.services.instances.keys().filter_map(move |name| state.services.member(name, Some(machine)).ok())
}

fn replaceable<'state>(state: &'state Snapshot, machine: &Name) -> impl Iterator<Item = MemberRecord<'state>> {
    members_on(state, machine).filter(|server| server.writes(state) && server.followers(state).next().is_some())
}

fn place(instance: &Address, machine: &Id<{ Kind::Machine }>) -> Address { instance.child(Segment::Machine(machine.name().clone())) }

fn waiting(reason: impl fmt::Display) -> Obstacle<DeploymentError> { Obstacle::wait(Until::After(PAUSE), reason) }
