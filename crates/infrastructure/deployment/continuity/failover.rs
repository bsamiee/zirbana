use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use itertools::chain;
use jiff::Timestamp;
use tokio::time::{sleep, timeout};
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::hosting::{self, Standbys};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::ProjectClient;
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, Divergence, OfflineServer, Promoted};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::replication::{self, Election, ElectionError, Former, LastPosition, Member, MemberName, Nonvoter, Quorum, Role, Standby};
use zirbana_postgres::statistics::WalReceiverStatus;
use zirbana_provisioning::graph::{Action, Change, Conflict};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Obstacle, Undo, Until};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Scope;

use self::messages::Messages;
use self::reports::Diverged;
use crate::changes::execution::Executor;
use crate::errors::refused;
use crate::machines::fencing;
use crate::operator::{Claimed, Operator};
use crate::services::ServiceTarget;
use crate::services::members::Attendance;
use crate::state::record::MemberRecord;
use crate::state::replication::Replication;
use crate::state::work::Infrastructure;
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
        let docker = self.docker.as_ref().map_err(DeploymentError::clone)?;
        Ok(ServiceTarget { docker, stored: self.stored })
    }

    async fn sample(&self) -> Result<Member, DeploymentError> {
        const ANSWER: Duration = Duration::from_secs(5);
        let target = self.target()?;
        let container = target.container();
        let sampling = timeout(ANSWER, docker::sample::<Member>(target.docker, &container));
        Ok(sampling.await.map_err(|_| DeploymentError::reported(FailureClass::Unavailable, format!("does not answer within {ANSWER:?}")))??)
    }
}

impl<'state> MemberRecord<'state> {
    fn address(self) -> Address { self.instance.address(self.name) }

    fn slot(self) -> Option<MemberName> { self.member.slot.as_deref()?.parse().ok() }

    fn writes(self, state: &Snapshot) -> bool { state.writes_on(self.name, self.machine.map(Id::name)) }

    fn is_fenced(self, state: &Snapshot) -> bool { self.machine.is_some_and(|on| state.condition(on.name()).fences.contains_key(&place(&self.address(), on))) }

    fn is_apart(self, state: &Snapshot) -> bool { self.is_fenced(state) && !self.writes(state) }

    fn is_replaceable(self, state: &'state Snapshot) -> bool { self.writes(state) && self.followers(state).next().is_some() }

    fn followers(self, state: &'state Snapshot) -> impl Iterator<Item = Self> {
        let others = state.services.members(self.name).filter(move |other| other.machine != self.machine && other.member.slot.is_some());
        others.filter(|other| other.machine.is_some_and(|on| state.target(on.name()).retains_work()))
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

    async fn perform(&self, work: Takeover, patience: Duration) -> Result<(), DeploymentError> {
        let (address, state) = (self.instance.operation(), self.holding.state());
        let open = state.open(&address);
        if open.is_none() && matches!(work.cause, Cause::Switchover { .. }) {
            let is_followed = self.member_answers(&state, self.others(&state, &work)).await.iter().flatten().any(follows);
            is_followed.ok_or_else(|| refused(self.instance, "no standby follows the writer closely enough to take over"))?;
        }
        let other = open.filter(|open| open.work_of::<Takeover>().is_none_or(|open| open.former != work.former));
        let change = match other {
            Some(other) => other.resumed(address),
            None => Change { conflict: Conflict::Amend, within: None, ..state.change(address, Action::Run, work.into()) },
        };
        let executor = Executor { claimed: Claimed::new(self, self.holding), patience: Some(patience), .. };
        let performing = executor.perform(change, async |step| {
            let work = step.work::<Takeover>()?;
            let since = step.request.at;
            step.proceed(TakeoverStage::Fencing, async |_, stage| Box::pin(self.advance(work, since, stage)).await, |_, _| Undo::Irreversible).await?;
            Ok(Outputs::default())
        });
        performing.await?;
        other.map_or(Ok(()), |_| Err(DeploymentError::waiting(format_args!("{} has ended an earlier failover and moves next", self.instance))))
    }

    // --- [STAGES]

    async fn advance(&self, work: &Takeover, since: Timestamp, stage: TakeoverStage) -> Result<Turn, DeploymentError> {
        let state = self.claim.current().await?;
        let is_back = work.cause == Cause::MachineLoss && !state.target(work.former.name()).is_down();
        let advancing = async {
            match (stage.clone(), &work.cause) {
                (TakeoverStage::Fencing | TakeoverStage::Electing { .. }, _) if is_back => Ok(Next::Stage(TakeoverStage::Returning { reason: format!("{} is back in service", work.former) })),
                (TakeoverStage::Fencing, Cause::Switchover { .. }) => Ok(self.hand_over(&state, work).await?),
                (TakeoverStage::Fencing, Cause::MachineLoss | Cause::Failure) => {
                    self.fence(&state, &work.former, SILENCE).await?;
                    let answers = self.member_answers(&state, self.others(&state, work)).await;
                    let heard = LastPosition::latest(answers.iter().flatten().flat_map(|member| &member.last_positions));
                    heard.map(|last| Next::Stage(TakeoverStage::Electing { last })).ok_or_else(|| waiting("no standby that answers knows how far the writer had come"))
                }
                (TakeoverStage::Electing { last }, _) => self.elect(&state, work, since, last).await,
                (TakeoverStage::Promoting { election, last }, _) => self.promote(&state, work, &election, last).await,
                (TakeoverStage::Settling, _) => Ok(self.settle(&state, &work.former).await?),
                (TakeoverStage::Returning { reason }, _) => Ok(self.give_back(&state, &work.former, reason).await?),
            }
        };
        advancing.await.or_else(|obstacle: Obstacle<DeploymentError>| obstacle.at(stage))
    }

    async fn hand_over(&self, state: &Snapshot, work: &Takeover) -> Result<Turn, DeploymentError> {
        let (writer, limit) = (state.services.member(&self.name, Some(work.former.name()))?, operation_timeout(&Address::from(&work.former)));
        let former = self.member_servers(state, [writer]).await.pop().ok_or_else(|| refused(self.instance, format!("has no record of its server on {}", work.former)))?;
        let halted = if former.sample().await.is_ok() {
            let server = former.target()?.postgres()?;
            let draining = server.with_poolers_drained(PATIENCE, async |undrained| {
                if undrained.transactions > 0 || !undrained.routers.is_empty() {
                    tracing::warn!(instance = %self.instance, ?undrained, "stops with open transactions");
                }
                Ok::<_, DeploymentError>(self.fence(state, &work.former, limit).await)
            });
            Box::pin(draining).await?
        } else {
            self.fence(state, &work.former, limit).await
        };
        let checkpoint = async {
            let docker = former.target()?.docker;
            let attendance = self.attendance(docker).await?.ok_or_else(|| refused(self.instance, "has no duty installed there that attends it"))?;
            Ok::<_, DeploymentError>(attendance.server.shutdown_checkpoint(docker, PATIENCE).await?)
        };
        let ended = match halted {
            Ok(_) => checkpoint.await.map_err(|failure| failure.to_string()),
            Err(Obstacle::Wait { reason, .. }) => Err(reason),
            Err(Obstacle::Failure(failure)) => return Err(failure),
        };
        Ok(Next::Stage(ended.map_or_else(|reason| TakeoverStage::Returning { reason }, |checkpoint| TakeoverStage::Electing { last: checkpoint })))
    }

    async fn elect(&self, state: &Snapshot, work: &Takeover, since: Timestamp, last: LastPosition) -> Result<Turn, Obstacle<DeploymentError>> {
        let writer = &self.fence(state, &work.former, SILENCE).await?;
        let replication = state.replication(&self.name).ok_or_else(|| refused(self.instance, "has no record of who writes"))?;
        let others = self.member_servers(state, self.others(state, work)).await;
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

    async fn promote(&self, state: &Snapshot, work: &Takeover, election: &Election, last: LastPosition) -> Result<Turn, Obstacle<DeploymentError>> {
        let writer = &self.fence(state, &work.former, SILENCE).await?;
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
        if let Err(failure) = logins {
            tracing::warn!(instance = %self.instance, error = %Report::new(failure), "not all logins are back on the new writer. The next `apply` issues them again");
        }
        self.holding.promote_writer(self.instance, on, (&promotion, &writer.fence.evidence)).await.map_err(DeploymentError::from)?;
        tracing::info!(instance = %self.instance, machine = %on, loss = %promotion.loss, "writes in place of {}", work.former);
        let settling = async { self.settle_restores(self.require(on)?).await };
        settling.await.unwrap_or_else(|reason| tracing::warn!(instance = %self.instance, %reason, "a restore that ended without the lost machine is not settled yet"));
        Ok(Next::Stage(TakeoverStage::Settling))
    }

    async fn settle(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>) -> Result<Turn, DeploymentError> {
        let retains = |machine: &&Id<{ Kind::Machine }>| state.target(machine.name()).retains_work();
        let writer = state.writer(&self.name)?.machine.filter(retains);
        for machine in writer.into_iter().flat_map(|writer| [writer, former]).filter(retains) {
            let (declared, scope) = (self.require(machine)?, self.scope_of(state, machine));
            let converging = async |claimed: &Claimed<'_>| Box::pin(claimed.converge_machine(declared, false)).await;
            let converged = self.claimed.claimed_as_planned(scope, format_args!("follow the writer of {}", self.instance), converging).await;
            if let Err(failure) = converged.and_then(|outcome| DeploymentError::all(outcome.into_errors())) {
                let reason = format!("{machine} does not run the relays and archives of the server that writes now: {failure}");
                return Ok(Next::Wait { stage: TakeoverStage::Settling, until: Until::NextRun, reason });
            }
        }
        Ok(Next::Complete(()))
    }

    async fn give_back(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>, reason: String) -> Result<Turn, DeploymentError> {
        if state.target(former.name()).retains_work() {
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

    fn others<'state>(&self, state: &'state Snapshot, work: &Takeover) -> impl Iterator<Item = MemberRecord<'state>> {
        let is_chosen = |on: &Id<{ Kind::Machine }>| !matches!(&work.cause, Cause::Switchover { to: Some(to) } if to != on);
        state.services.members(&self.name).filter(move |server| server.machine.is_some_and(|on| *on != work.former && is_chosen(on)))
    }

    async fn fence(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>, within: Duration) -> Result<FencedWriter<'_>, Obstacle<DeploymentError>> {
        let writer = place(self.instance, former);
        let member = state.services.member(&self.name, Some(former.name())).ok().and_then(MemberRecord::slot).ok_or_else(|| refused(&writer, "is no member of a cluster"))?;
        let fenced = self.claimed.fence(self.holding, former.name(), &BTreeSet::from([writer]), within).await?;
        fenced.map(|fence| FencedWriter { member, fence }).map_err(|unproven| Obstacle::wait(Until::NextRun, unproven))
    }

    async fn stays_silent(&self, former: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let state = self.claim.current().await?;
        let is_writer = state.replication(&self.name).is_some_and(|replication| replication.writer == *former);
        let answering = async {
            while is_writer && self.silence(&state, &self.name).await.is_some_and(|silence| silence.is_failure()) {
                sleep(PAUSE).await;
            }
        };
        Ok(timeout(PATIENCE, answering).await.is_err())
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
            self.holding.record_quorum(self.instance, quorum.clone()).await?;
        }
        let nonvoter = Nonvoter::new(member.clone(), quorum.as_ref())?;
        let inspect = async |divergence: &Divergence, server: OfflineServer<'_>| {
            let comparing = timeout(SETTLING, self.compare_messages(&state, &self.name, divergence, server)).await;
            let compared = comparing.unwrap_or_else(|_| Err(refused(self.instance, format!("its partners did not answer within {SETTLING:?}"))));
            let messages = compared.unwrap_or_else(|failure| vec![Messages::Unread { database: None, reason: failure.to_string() }]);
            let Divergence { fork, end, commits, .. } = divergence;
            let diverged = Diverged { machine: machine.id.clone(), at: Timestamp::now(), fork: *fork, end: *end, commits: commits.clone(), messages };
            self.record_divergence(&self.name, diverged).await
        };
        attendance.server.join(&docker, &nonvoter, REJOINING, inspect).await?;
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
        let record = async |quorum: &Quorum| Ok::<_, DeploymentError>(self.holding.record_quorum(self.instance, quorum.clone()).await?);
        let enforcing = server.with_cluster(ADMINISTRATOR, async |connection| Ok::<_, PostgresError>(policy.enforce(recorded, connection, SILENCE, async |_: &str| Ok(()), record).await));
        enforcing.await?.map(drop)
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
    Takeover(Takeover),
    Decision(String),
    Return(Id<{ Kind::Machine }>),
    Proof,
}

impl Due {
    pub fn of(state: &Snapshot, environment: &Environment, name: &Name, silence: Option<Silence>) -> Vec<Self> {
        let address = state.services.address(name);
        let (Some(replication), Some(standbys)) = (state.replication(name), standbys(environment, &address)) else { return Vec::new() };
        let open = open(state, &address).cloned().map(Self::Takeover);
        let is_settling = state.record(&address.operation()).and_then(Record::stage::<TakeoverStage>) == Some(TakeoverStage::Settling);
        if open.is_some() && !is_settling {
            return Vec::from_iter(open);
        }
        let former = &replication.writer;
        let loss = state.machine_operation(former.name()).filter(|_| state.target(former.name()).is_lost());
        let (cause, since, event) = match (&loss, silence.filter(Silence::is_failure)) {
            (Some(loss), _) => (Cause::MachineLoss, loss.request.at, format!("lost its writer on {former}")),
            (None, Some(Silence { since, .. })) => (Cause::Failure, since, format!("has not heard its writer on {former} since {since}")),
            (None, None) => {
                let is_active = |on: &&Id<{ Kind::Machine }>| environment.machines.find(*on).is_some_and(|machine| state.target(machine).accepts_work());
                let returning = state.services.members(name).filter(|server| server.is_apart(state)).filter_map(|server| server.machine).find(is_active);
                return chain!(open, returning.cloned().map(Self::Return), is_unproven(replication, standbys).then_some(Self::Proof)).collect();
            }
        };
        let is_repeated = |silence: Silence| replication.failovers.last().is_some_and(|last| elapsed(last.at, silence.at) < Duration::from_hours(1));
        let next = match unattended(state, &address, standbys, since) {
            Ok(_) if loss.is_none() && silence.is_some_and(is_repeated) => Err("that server took over less than an hour before, so the next one may fail as well"),
            Ok(max_lag) => Ok(loss.is_none_or(|loss| *loss.stage == MachineStage::Fencing).then(|| Self::Takeover(Takeover { former: former.clone(), cause, max_lag }))),
            Err(reason) => Err(reason),
        };
        let choose = |reason: &str| Some(Self::Decision(format!("{event}, and {reason}. `zirbana database promote {} {name}` shows which standby can take over", environment.id.name())));
        chain!(open, next.unwrap_or_else(choose)).collect()
    }

    async fn perform(self, operator: &Operator<'_>, instance: &Address) -> Result<(), DeploymentError> {
        match self {
            Self::Takeover(work) => {
                let former = work.former.clone();
                let taking_over = operator.failing_over(instance, Some(&former), format!("replace the writer of {instance}"), async |failover| {
                    let is_begun = open(&failover.holding.state(), instance).is_some_and(|open| open.former == former);
                    let is_due = is_begun || work.cause != Cause::Failure || failover.run.bounded(async || failover.stays_silent(&former).await).await?;
                    if is_due { failover.perform(work, Duration::ZERO).await } else { Ok(()) }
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
        self.failing_over(&address, Some(&former), format!("replace the writer of {address}"), async |failover| failover.perform(work, REJOINING).await).await?;
        let state = self.state().await?;
        let is_apart = state.services.member(instance, Some(former.name())).is_ok_and(|server| server.is_apart(&state));
        let rejoining = (is_apart && state.target(former.name()).retains_work()).then(|| self.rejoin_standby(&address, &former));
        OptionFuture::from(rejoining).await.unwrap_or(Ok(()))
    }

    async fn requested_takeover(&self, state: &Snapshot, instance: &Name, to: Option<Id<{ Kind::Machine }>>, max_lag: Option<u64>) -> Result<Takeover, DeploymentError> {
        let (address, replication) = (state.services.address(instance), state.replication(instance).ok_or_else(|| DeploymentError::refused(instance, "has no standby that could take over"))?);
        let former = &replication.writer;
        (to.as_ref() != Some(former)).ok_or_else(|| refused(&address, format!("writes on {former} already")))?;
        let answer = self.member_answers(state, state.writer(instance)).await.pop().ok_or_else(|| refused(&address, format!("has no record of its server on {former}")))?;
        let cause = match (answer, to) {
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
        let entrance = machine.map(|machine| Address::from(machine).child(Segment::Ingress).operation());
        let scope = Scope::write(iter::once(instance.operation()).chain(machine.map(|machine| Address::from(machine).operation()))).except(entrance);
        Box::pin(self.claimed(scope, command, async |claimed| work(Failover::new(*claimed, claimed.claim, instance)?).await)).await
    }

    // --- [MEMBERS]

    pub(crate) fn awaits_takeover(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool {
        let Some(loss) = state.machine_operation(machine.name()) else { return false };
        let mut written = state.services.servers_on(Some(machine.name())).filter(|server| server.is_replaceable(state));
        written.any(|server| standbys(self.environment, &server.address()).is_some_and(|standbys| unattended(state, &server.address(), standbys, loss.request.at).is_ok()))
    }

    async fn member_servers<'state>(&self, state: &'state Snapshot, members: impl IntoIterator<Item = MemberRecord<'state>>) -> Vec<MemberServer<'state>> {
        let opening = members.into_iter().filter_map(|stored| Some((stored, stored.machine?))).map(async |(stored, on)| {
            let opened = timeout(SILENCE, async { self.docker(self.require(on)?, state).await }).await;
            let docker = opened.unwrap_or_else(|_| Err(DeploymentError::reported(FailureClass::Unavailable, format!("{on} does not answer within {SILENCE:?}"))));
            MemberServer { on, stored, docker }
        });
        join_all(opening).await
    }

    async fn member_answers<'state>(&self, state: &'state Snapshot, members: impl IntoIterator<Item = MemberRecord<'state>>) -> Vec<Result<Member, DeploymentError>> {
        join_all(self.member_servers(state, members).await.iter().map(MemberServer::sample)).await
    }

    async fn silence(&self, state: &Snapshot, name: &Name) -> Option<Silence> {
        let writer = state.replication(name).and_then(|_| state.writer(name).ok())?;
        (writer.is_replaceable(state) && state.target(writer.machine?.name()).retains_work()).then_some(())?;
        let server = self.member_servers(state, [writer]).await.pop()?;
        let target = server.target().ok()?;
        timeout(SILENCE, target.docker.container(&target.container())).await.ok()?.ok()?;
        if server.sample().await.is_ok() {
            return None;
        }
        let answers = self.member_answers(state, writer.followers(state)).await;
        let (youngest, at) = (answers.iter().flatten().filter_map(Member::silence).min()?, Timestamp::now());
        Some(Silence { since: at - youngest, at })
    }
}

impl Claimed<'_> {
    pub(crate) async fn vacate_databases(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let work = Takeover { former: machine.id.clone(), cause: Cause::Switchover { to: None }, max_lag: 0 };
        let written = |state: &Snapshot| state.services.servers_on(Some(machine.id.name())).filter(|server| server.is_replaceable(state)).map(MemberRecord::address).collect();
        let left = self.failing_over_on(machine, written, async |failover| failover.perform(work.clone(), PATIENCE).await).await?;
        DeploymentError::all(left.into_values().map(DeploymentError::waiting))
    }

    pub(crate) async fn rejoin_databases(&self, machine: &Machine) -> Result<BTreeMap<Address, String>, DeploymentError> {
        let apart = |state: &Snapshot| state.services.servers_on(Some(machine.id.name())).filter(|server| server.is_apart(state)).map(MemberRecord::address).collect();
        self.failing_over_on(machine, apart, async |failover| failover.rejoin(machine).await).await
    }

    async fn failing_over_on(
        &self,
        machine: &Machine,
        due: impl Fn(&Snapshot) -> BTreeSet<Address>,
        work: impl AsyncFn(Failover<'_>) -> Result<(), DeploymentError>,
    ) -> Result<BTreeMap<Address, String>, DeploymentError> {
        let state = self.run.bounded(async || Ok::<_, DeploymentError>(self.claim.with_current_writers().await?)).await?;
        let working = due(&state).into_iter().map(async |instance| {
            let worked = Box::pin(self.beside([instance.operation()], async |holding| work(Failover::new(*self, holding.claim, &instance)?).await)).await;
            let left = DeploymentError::contained(worked)?.err().map(|failure| format!("{instance} on {}: {failure}", machine.id));
            Ok(left.map(|reason| (instance, reason)))
        });
        Ok(DeploymentError::settled::<_, Vec<_>>(working).await?.into_iter().flatten().collect())
    }
}

// --- [QUESTIONS]

fn standbys(environment: &Environment, instance: &Address) -> Option<Standbys> { environment.instances.find(instance)?.standbys }

fn automatic(standbys: Standbys) -> Option<u64> {
    match standbys.failover() {
        hosting::Failover::Manual => None,
        hosting::Failover::Lossless => Some(0),
        hosting::Failover::MaxLag(size) => Some(size.0.get()),
    }
}

fn open<'state>(state: &'state Snapshot, instance: &Address) -> Option<&'state Takeover> { state.open(&instance.operation())?.work_of::<Takeover>() }

fn is_unproven(replication: &Replication, standbys: Standbys) -> bool {
    let is_weaker = |quorum: &Quorum| quorum.timeline() != replication.timeline || quorum.policy().synchronous() < usize::from(standbys.synchronous);
    !replication.failovers.is_empty() && replication.quorum.as_ref().is_none_or(is_weaker)
}

fn elapsed(since: Timestamp, at: Timestamp) -> Duration { Duration::try_from(at.duration_since(since)).unwrap_or_default() }

fn unattended<'state>(state: &'state Snapshot, instance: &Address, standbys: Standbys, since: Timestamp) -> Result<u64, &'state str> {
    let replaces = |last: &&Request<Infrastructure>| last.work_of::<Takeover>().is_some_and(|work| !matches!(work.cause, Cause::Switchover { .. }));
    let last = state.record(&instance.operation()).and_then(Record::last).filter(|last| last.ended().is_some_and(|ended| ended >= since));
    last.filter(replaces).and_then(Request::rejection).map_or_else(|| automatic(standbys).ok_or("its `failover` leaves the choice to you"), Err)
}

fn place(instance: &Address, machine: &Id<{ Kind::Machine }>) -> Address { instance.child(Segment::Machine(machine.name().clone())) }

const fn follows(member: &Member) -> bool { matches!(member.role, Role::Standby(Standby { receiver: Some(WalReceiverStatus::Streaming), is_paused: false, .. })) }

fn waiting(reason: impl fmt::Display) -> Obstacle<DeploymentError> { Obstacle::wait(Until::After(PAUSE), reason) }
