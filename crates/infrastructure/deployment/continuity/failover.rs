use core::marker::PhantomData;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use jiff::Timestamp;
use tokio::time::{Instant, sleep, timeout};
use zirbana::environment::Environment;
use zirbana::hosting::{self, Standbys};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::Docker;
use zirbana_postgres::docker::{self, DivergedServer, Divergence};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::replication::{self, Contact, Election, ElectionError, Former, LastPosition, Member, MemberName, Nonvoter, Promotion, Quorum, Role, Standby};
use zirbana_postgres::roles::Login;
use zirbana_postgres::statistics::{Sample, WalReceiverStatus};
use zirbana_postgres::{Connection, PostgresError, Server};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change, Reason};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Undo, Until};
use zirbana_provisioning::record::Record;
use zirbana_state::{Scope, StateFailure};

use self::messages::{Messages, compare};
use self::reports::Diverged;
use super::recovery;
use crate::changes::execution::Executor;
use crate::changes::operation_timeout;
use crate::definition::target;
use crate::errors::{both, refused};
use crate::host::{Host, Run};
use crate::machines::fencing::{self, FenceError, fence, lift};
use crate::operator::Operator;
use crate::plan::graph::Unclaimed;
use crate::releases::{claimed_by, converge_machine};
use crate::services::ServiceTarget;
use crate::services::members::Attendance;
use crate::state::availability::Vacancy;
use crate::state::record::MemberRecord;
use crate::state::replication::{Replication, ReplicationClaim};
use crate::state::work::failover::{Cause, Takeover, TakeoverStage};
use crate::state::work::lifecycle::LossStage;
use crate::state::work::{Infrastructure, Resource};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

pub mod messages;
pub mod reports;

// --- [VALUES] --------------------------------------------------------------------------

const PAUSE: Duration = Duration::from_secs(5);

const ANSWER: Duration = Duration::from_secs(5);

const SILENCE: Duration = Duration::from_secs(10);

const PATIENCE: Duration = Duration::from_mins(1);

const SETTLING: Duration = Duration::from_mins(3);

const REJOINING: Duration = Duration::from_mins(10);

const UNHEARD: Duration = Duration::from_mins(2);

const PROBATION: Duration = Duration::from_hours(1);

const UNREADY: &str = "no standby follows the writer closely enough to take over";

// --- [TYPES] ---------------------------------------------------------------------------

type Turn = Next<TakeoverStage, Outputs<Infrastructure>>;

struct Fenced<'claim>(MemberName, PhantomData<fencing::Fence<'claim>>);

impl replication::Fence for Fenced<'_> {
    fn member(&self) -> &MemberName { &self.0 }
}

struct Follower<'state> {
    name: MemberName,
    stored: MemberRecord<'state>,
    docker: Result<Docker, DeploymentError>,
}

impl Follower<'_> {
    async fn sample(&self, container: &str) -> Result<Member, DeploymentError> {
        let docker = self.docker.as_ref().map_err(|unreached| DeploymentError::reported(FailureClass::Unavailable, Report::new(unreached).to_string()))?;
        sample(docker, container).await
    }
}

struct Promoting<'run> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    environment: &'run Environment,
    claim: &'run Claim,
    holding: &'run Claim,
    instance: &'run Address,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Promoting<'_> {
    async fn perform(&self, work: Option<Takeover>, patience: Option<Duration>) -> Result<(), DeploymentError> {
        let address = self.instance.operation();
        let renewed = work.as_ref().filter(|work| open(&self.holding.state(), self.instance).is_some_and(|open| open.former == work.former));
        if let Some(work) = renewed {
            self.holding.record(&address, |record| record.latest.iter_mut().for_each(|open| open.work = work.clone().into())).await?;
        }
        let state = self.holding.state();
        let record = state.record(&address);
        let change = match (record.and_then(Record::open), work) {
            (None, None) => return Ok(()),
            (Some(open), _) => open.resumed(address.clone()),
            (None, Some(work)) => Change { address: address.clone(), action: Action::Run, reason: Reason::Requested, work: work.into(), basis: record.and_then(Record::basis), supersedes: true, .. },
        };
        Executor { run: self.run, claim: self.holding, patience, .. }.perform(change, async |step| self.take_over(step).await).await.map(drop)
    }

    async fn take_over(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let work = Takeover::work(&step.change.work).cloned().ok_or_else(|| refused(self.instance, "has a record of another kind where its failover stands"))?;
        let since = step.request.at;
        step.proceed(TakeoverStage::Fencing, async |_, stage| Box::pin(self.advance((&work, since), stage)).await, |_, _| Undo::Irreversible).await
    }

    // --- [STAGES]

    async fn advance(&self, (work, since): (&Takeover, Timestamp), stage: TakeoverStage) -> Result<Turn, DeploymentError> {
        let state = self.claim.current().await?;
        let is_back = work.cause == Cause::MachineLoss && !state.is_down(work.former.name());
        match (stage, &work.cause) {
            (TakeoverStage::Fencing | TakeoverStage::Electing { .. }, _) if is_back => Ok(Next::Stage(TakeoverStage::Returning { reason: format!("{} is back in service", work.former) })),
            (TakeoverStage::Fencing, Cause::Switchover { to }) => self.hand_over(&state, work, to.as_ref()).await,
            (stage @ TakeoverStage::Fencing, Cause::MachineLoss | Cause::Failure) => Ok(match self.fence(&state, &work.former, SILENCE).await? {
                Ok(_) => Next::Stage(TakeoverStage::Electing { last: None }),
                Err(reason) => Next::Wait { stage, until: Until::NextRun, reason },
            }),
            (TakeoverStage::Electing { last }, _) => self.elect(&state, (work, since), last).await,
            (TakeoverStage::Promoting { election, last }, _) => self.promote(&state, work, *election, last).await,
            (TakeoverStage::Settling, _) => self.settle(&state, &work.former).await,
            (TakeoverStage::Returning { reason }, _) => self.give_back(&state, &work.former, reason).await,
        }
    }

    async fn hand_over(&self, state: &Snapshot, work: &Takeover, to: Option<&Id<{ Kind::Machine }>>) -> Result<Turn, DeploymentError> {
        let (writer, limit) = (state.services.member(self.name(state)?, Some(work.former.name()))?, operation_timeout(&Address::from(&work.former)));
        let docker = self.operator.docker(Some(work.former.name()), state).await?;
        let halted = if is_fenced(state, writer) {
            self.fence(state, &work.former, limit).await?
        } else {
            let is_ready = self.has_successor(state, &work.former, to).await?;
            if !is_ready {
                return Ok(Next::Undone { reason: UNREADY.to_owned() });
            }
            let server = self.target(&docker, writer).postgres()?;
            let draining = server.with_poolers_drained(PATIENCE, async |undrained| {
                if undrained.transactions > 0 || !undrained.routers.is_empty() {
                    tracing::warn!(instance = %self.instance, ?undrained, "stops with open transactions");
                }
                self.fence(state, &work.former, limit).await
            });
            Box::pin(draining).await?
        };
        let checkpoint = async {
            halted.map_err(|reason| DeploymentError::reported(FailureClass::Refused, reason))?;
            let machine = self.machine(&work.former)?;
            let host = zirbana_machine::Machine::from(self.operator.connections(self.environment).client(machine, state).await?);
            let attendance = Attendance::read(&host, &self.operator.project, writer.name).await?.ok_or_else(|| refused(self.instance, "has no duty installed there that attends it"))?;
            Ok::<_, DeploymentError>(attendance.server.shutdown_checkpoint(&docker, PATIENCE).await?)
        };
        Ok(Next::Stage(match checkpoint.await {
            Ok(checkpoint) => TakeoverStage::Electing { last: Some(LastPosition::Final(checkpoint)) },
            Err(failure) => TakeoverStage::Returning { reason: Report::new(failure).to_string() },
        }))
    }

    async fn elect(&self, state: &Snapshot, (work, since): (&Takeover, Timestamp), last: Option<LastPosition>) -> Result<Turn, DeploymentError> {
        let proof = match self.fence(state, &work.former, SILENCE).await? {
            Ok(proof) => proof,
            Err(reason) => return Ok(Next::Wait { stage: TakeoverStage::Electing { last }, until: Until::NextRun, reason }),
        };
        let name = self.name(state)?;
        let replication = state.replication(name).ok_or_else(|| refused(self.instance, "has no record of who writes"))?;
        let to = if let Cause::Switchover { to } = &work.cause { to.as_ref() } else { None };
        let (followers, container) = (self.followers(state, &work.former, to).await?, self.operator.project.container_name(name));
        let ask = async || -> BTreeMap<MemberName, Result<Member, DeploymentError>> {
            join_all(followers.iter().map(async |follower| (follower.name.clone(), follower.sample(&container).await))).await.into_iter().collect()
        };
        let known = match last {
            Some(last) => Some(last),
            None => self.heard(&followers, ask().await.values().flatten()).await,
        };
        let Some(known) = known else { return Ok(waiting(TakeoverStage::Electing { last }, "no standby that answers knows how far the writer had come")) };
        let ancestors = replication.failovers.iter().map(|failover| (failover.divergence.timeline, failover.divergence.lsn)).collect();
        let former = Former { last: known, quorum: replication.quorum.as_ref(), ancestors: &ancestors, limits: &BTreeMap::new() };
        let is_planned = matches!(work.cause, Cause::Switchover { .. });
        let is_early = !is_planned && elapsed(since, Timestamp::now()) < SETTLING;
        let is_repeated = |refusal: &ElectionError| matches!(refusal, ElectionError::Held(_) | ElectionError::Outdated { .. }) || is_early && refusal.is_transient();
        match Election::hold(&proof, former, work.max_lag, PATIENCE, ask).await {
            Ok(election) => Ok(Next::Stage(TakeoverStage::Promoting { election: Box::new(election), last: Some(known) })),
            Err(PostgresError::Election(refusal)) if is_repeated(&refusal) => Ok(waiting(TakeoverStage::Electing { last: Some(known) }, &refusal)),
            Err(PostgresError::Election(refusal)) => Ok(Next::Stage(TakeoverStage::Returning { reason: refusal.to_string() })),
            Err(failure) => Err(failure.into()),
        }
    }

    async fn promote(&self, state: &Snapshot, work: &Takeover, election: Election, last: Option<LastPosition>) -> Result<Turn, DeploymentError> {
        let stage = || TakeoverStage::Promoting { election: Box::new(election.clone()), last };
        let proof = match self.fence(state, &work.former, SILENCE).await? {
            Ok(proof) => proof,
            Err(reason) => return Ok(Next::Wait { stage: stage(), until: Until::NextRun, reason }),
        };
        let name = self.name(state)?;
        let elected = state.services.members(name).find(|server| member_name(*server).as_ref() == Some(election.member()));
        let (elected, machine) =
            elected.and_then(|server| Some((server, server.machine?))).ok_or_else(|| refused(self.instance, format!("no longer has the member `{}` that was elected", election.member())))?;
        let docker = self.holding.fenced(self.operator.docker(Some(machine.name()), state).await?);
        let (server, valid) = (self.target(&docker, elected).postgres()?, state.valid_logins(name)?);
        let restoring = async || match server.restore_logins(&valid).await {
            Err(_) => server.restore_logins(&valid).await,
            restored => restored,
        };
        let promoting = async |Login { user, password }: Login<'_>| {
            let signed_in = Server { administrator: Connection { user, password, ..server.administrator }, ..*server };
            let promoting = signed_in.with_session(ADMINISTRATOR, async |connection| {
                Ok::<_, PostgresError>(election.clone().promote(&proof, connection, PATIENCE, async |_: &Promotion| Ok::<_, PostgresError>(restoring().await)).await)
            });
            promoting.await
        };
        let promoted = match (promoting(valid.administrator).await, valid.former_administrator) {
            (Err(refused), Some(former)) if matches!(refused.code(), Some("28P01" | "28000")) => promoting(former).await,
            (promoted, _) => promoted,
        };
        let (promotion, restored) = match promoted? {
            Ok(promoted) => promoted,
            Err(PostgresError::Election(ElectionError::Outdated { .. })) => return Ok(Next::Stage(TakeoverStage::Electing { last })),
            Err(PostgresError::Election(refusal)) => return Ok(waiting(stage(), &refusal)),
            Err(failure) => return Err(failure.into()),
        };
        restored
            .err()
            .into_iter()
            .for_each(|failure| tracing::warn!(instance = %self.instance, error = %Report::new(failure), "not all logins are back on the new writer. The next `apply` issues them again"));

        // --- [RECORD]

        let writer = self.instance.child(Segment::Machine(work.former.name().clone()));
        let current = self.claim.current().await?;
        let evidence = current.condition(work.former.name()).and_then(|condition| condition.fences.get(&writer)).map(|fenced| fenced.evidence.clone());
        let evidence = evidence.ok_or_else(|| refused(&writer, "is no longer recorded as fenced"))?;
        self.holding.replicating(&self.owners(), async |replicating| Ok(replicating.promote(self.instance, machine, (&promotion, &evidence)).await?)).await?;
        tracing::info!(instance = %self.instance, %machine, loss = %promotion.loss, "writes in place of {}", work.former);
        match recovery::settle_for(self.run, self.operator, self.claim, self.machine(machine)?).await {
            Ok(Vacancy::Ready) => (),
            Ok(Vacancy::Waiting { reason }) => tracing::warn!(instance = %self.instance, reason, "a restore that ended without the lost machine is not settled yet"),
            Err(failure) => tracing::warn!(instance = %self.instance, error = %Report::new(failure), "a restore that ended without the lost machine is not settled yet"),
        }
        Ok(Next::Stage(TakeoverStage::Settling))
    }

    async fn settle(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>) -> Result<Turn, DeploymentError> {
        let writer = state.writer(self.name(state)?)?.machine.filter(|writer| state.retains_work(writer.name()));
        let serving = writer.into_iter().chain(writer.map(|_| former).filter(|former| state.retains_work(former.name())));
        for machine in serving {
            if let Err(failure) = self.supervise(state, self.machine(machine)?).await {
                let reason = format!("{machine} does not run the relays and archives of the server that writes now: {}", Report::new(failure));
                return Ok(Next::Wait { stage: TakeoverStage::Settling, until: Until::NextRun, reason });
            }
        }
        Ok(Next::Complete(Outputs::default()))
    }

    async fn supervise(&self, state: &Snapshot, machine: &Machine) -> Result<(), DeploymentError> {
        let mut missing = BTreeSet::new();
        loop {
            let scope = claimed_by(state, self.environment, &machine.id).writing(&missing);
            let converging =
                self.operator.claimed(self.run, scope, format!("follow the writer of {}", self.instance), async |claim| Box::pin(converge_machine(self.run, self.operator, claim, machine)).await);
            let failure = match converging.await {
                Ok(outcome) => break DeploymentError::all(outcome.into_errors()),
                Err(failure) => failure,
            };
            let unclaimed = failure.find::<Unclaimed>().map(|unclaimed| unclaimed.missing.clone()).filter(|unclaimed| !unclaimed.is_subset(&missing));
            missing.extend(unclaimed.ok_or(failure)?);
        }
    }

    async fn give_back(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>, reason: String) -> Result<Turn, DeploymentError> {
        if state.retains_work(former.name()) {
            let host = zirbana_machine::Machine::from(self.operator.connections(self.environment).client(self.machine(former)?, state).await?);
            if let Some(attendance) = Attendance::read(&host, &self.operator.project, self.name(state)?).await? {
                attendance.resume(host).await?;
            }
        }
        lift(self.claim, former.name(), &BTreeSet::from([self.instance.child(Segment::Machine(former.name().clone()))])).await?;
        Ok(Next::Undone { reason })
    }

    // --- [MEMBERS]

    fn name<'state>(&self, state: &'state Snapshot) -> Result<&'state Name, DeploymentError> {
        state.services.server(self.instance).map(|(name, _)| name).ok_or_else(|| refused(self.instance, "is not recorded any more"))
    }

    fn owners(&self) -> BTreeSet<Address> { BTreeSet::from([self.instance.clone()]) }

    fn machine(&self, on: &Id<{ Kind::Machine }>) -> Result<&Machine, DeploymentError> { target::machine(self.environment, on) }

    const fn target<'target>(&'target self, docker: &'target Docker, stored: MemberRecord<'target>) -> ServiceTarget<'target> {
        ServiceTarget { docker, project: &self.operator.project, stored, bound: self.run.parallel }
    }

    async fn followers<'state>(&self, state: &'state Snapshot, former: &Id<{ Kind::Machine }>, to: Option<&Id<{ Kind::Machine }>>) -> Result<Vec<Follower<'state>>, DeploymentError> {
        let others = state.services.members(self.name(state)?).filter_map(|stored| Some((member_name(stored)?, stored, stored.machine?)));
        let others = others.filter(|(.., on)| *on != former && to.is_none_or(|to| to == *on));
        Ok(join_all(others.map(async |(name, stored, on)| Follower { name, stored, docker: self.operator.docker(Some(on.name()), state).await })).await)
    }

    async fn has_successor(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>, to: Option<&Id<{ Kind::Machine }>>) -> Result<bool, DeploymentError> {
        let (followers, container) = (self.followers(state, former, to).await?, self.operator.project.container_name(self.name(state)?));
        let answers = join_all(followers.iter().map(async |follower| follower.sample(&container).await)).await;
        let is_ready =
            |answer: &Result<Member, DeploymentError>| matches!(answer, Ok(Member { role: Role::Standby(Standby { receiver: Some(WalReceiverStatus::Streaming), is_paused: false, .. }), .. }));
        Ok(answers.iter().any(is_ready))
    }

    async fn heard<'answer>(&self, followers: &[Follower<'_>], answers: impl Iterator<Item = &'answer Member>) -> Option<LastPosition> {
        let heard = LastPosition::latest(answers.filter_map(LastPosition::heard_by));
        let saved = join_all(followers.iter().map(async |follower| {
            let server = self.target(follower.docker.as_ref().ok()?, follower.stored).postgres().ok()?;
            let saved = timeout(SILENCE, server.with_session(ADMINISTRATOR, async |connection| LastPosition::saved(connection).await)).await;
            saved.ok()?.ok()?
        }));
        LastPosition::latest(heard.into_iter().chain(saved.await.into_iter().flatten()))
    }

    async fn fence(&self, state: &Snapshot, former: &Id<{ Kind::Machine }>, within: Duration) -> Result<Result<Fenced<'_>, String>, DeploymentError> {
        let writer = self.instance.child(Segment::Machine(former.name().clone()));
        let member = member_name(state.services.member(self.name(state)?, Some(former.name()))?).ok_or_else(|| refused(&writer, "is no member of a cluster"))?;
        match fence(self.operator, self.claim, self.holding, former.name(), &BTreeSet::from([writer]), within).await {
            Ok(_) => Ok(Ok(Fenced(member, PhantomData))),
            Err(unproven @ FenceError::Unproven { .. }) => Ok(Err(unproven.to_string())),
            Err(FenceError::Failed(failure)) => Err(failure),
        }
    }

    async fn stays_silent(&self, former: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let (state, end) = (self.claim.current().await?, Instant::now() + PATIENCE);
        let name = self.name(&state)?;
        let is_silent = async || state.replication(name).is_some_and(|held| held.writer == *former) && silence(self.operator, &state, name).await.is_some_and(|silence| silence.is_failure());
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
                self.has_successor(&state, &work.former, None).await?.ok_or_else(|| refused(self.instance, UNREADY))?;
                self.perform(Some(work), Some(PATIENCE)).await
            }
        }
    }

    // --- [RETURN]

    async fn rejoin(&self, machine: &Machine) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        let name = self.name(&state)?;
        let client = self.operator.connections(self.environment).client(machine, &state).await?;
        let (docker, host) = (self.claim.fenced(self.operator.engine(&client)?), zirbana_machine::Machine::from(client));
        let writer = BTreeSet::from([self.instance.child(Segment::Machine(machine.id.name().clone()))]);
        let Some(attendance) = Attendance::read(&host, &self.operator.project, name).await? else { return lift(self.claim, machine.id.name(), &writer).await };
        let member = &attendance.server.membership.name;
        let recorded = state.replication(name).and_then(|replication| replication.quorum.as_ref());
        let quorum = recorded.map(|quorum| quorum.without(member));
        if let Some(quorum) = quorum.as_ref().filter(|quorum| recorded != Some(*quorum)) {
            self.holding.replicating(&self.owners(), async |replicating| Ok(replicating.record_quorum(self.instance, quorum.clone()).await?)).await?;
        }
        let nonvoter = Nonvoter::new(member, quorum.as_ref()).map_err(|error| DeploymentError::foreign(FailureClass::Refused, error))?;
        let inspect = async |divergence: &Divergence, server: DivergedServer<'_>| {
            let comparing = timeout(SETTLING, compare((self.run, self.operator, self.environment), (&state, name), divergence, server)).await;
            let compared = comparing.unwrap_or_else(|_| Err(refused(self.instance, format!("its partners did not answer within {SETTLING:?}"))));
            let messages = compared.unwrap_or_else(|failure| vec![Messages::Unread { database: None, reason: Report::new(failure).to_string() }]);
            Diverged::new(&machine.id, divergence, messages).keep(self.operator, name).await
        };
        attendance.server.join(&docker, nonvoter, REJOINING, inspect).await?;
        lift(self.claim, machine.id.name(), &writer).await?;
        attendance.resume(host).await
    }
}

// --- [DUTY]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Silence {
    pub since: Timestamp,
    pub at: Timestamp,
}

impl Silence {
    fn is_failure(&self) -> bool { elapsed(self.since, self.at) >= UNHEARD }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Due {
    Takeover { former: Id<{ Kind::Machine }>, work: Option<Takeover> },
    Decision(String),
    Upkeep { returning: Option<Id<{ Kind::Machine }>>, is_unproven: bool },
}

impl Due {
    #[must_use]
    pub fn of(state: &Snapshot, environment: &Environment, name: &Name, silence: Option<Silence>) -> Vec<Self> {
        let address = state.services.address(name);
        let (Some(replication), Some(standbys)) = (state.replication(name), standbys(environment, &address)) else { return Vec::new() };
        let former = &replication.writer;
        let record = state.record(&address.operation());
        let open = open(state, &address).map(|open| Self::Takeover { former: open.former.clone(), work: None });
        let is_settling = record.and_then(Record::stage::<TakeoverStage>) == Some(TakeoverStage::Settling);
        let is_lost = state.is_lost(former.name());
        let silent = silence.filter(|silence| !is_lost && silence.is_failure());
        let next = || {
            if !is_lost && silent.is_none() {
                let is_active = |on: &Id<{ Kind::Machine }>| environment.machines.iter().any(|machine| machine.id == *on && state.availability(machine).accepts_work());
                let mut apart = state.services.members(name).filter(|server| is_fenced(state, *server) && !writes(state, *server)).filter_map(|server| server.machine);
                let (returning, is_unproven) = (apart.find(|on| is_active(on)).cloned(), is_unproven(replication, standbys));
                return (returning.is_some() || is_unproven).then_some(Self::Upkeep { returning, is_unproven });
            }
            let (cause, event, since) = match silent {
                Some(Silence { since, .. }) => (Cause::Failure, format!("has not heard its writer on {former} since {since}"), Some(since)),
                None => (Cause::MachineLoss, format!("lost its writer on {former}"), lost_since(state, former)),
            };
            let choose = |reason: &str| {
                let command = format!("zirbana database promote {} {name}", environment.id.name());
                Self::Decision(format!("{event}, and {reason}. `{command}` shows which standby can take over"))
            };
            let is_fencing = || state.record(&Address::from(former).operation()).and_then(Record::stage::<LossStage>) == Some(LossStage::Fencing);
            let is_new = silent.zip(replication.failovers.last()).is_some_and(|(silent, last)| elapsed(last.at, silent.at) < PROBATION);
            match (since.and_then(|since| refusal(state, &address, since)), automatic(standbys)) {
                (Some(refusal), _) => Some(choose(refusal)),
                (None, None) => Some(choose("its `failover` leaves the choice to you")),
                (None, Some(_)) if is_new => Some(choose("that server took over less than an hour before, so the next one may fail as well")),
                (None, Some(max_lag)) => (silent.is_some() || is_fencing()).then(|| Self::Takeover { former: former.clone(), work: Some(Takeover { former: former.clone(), cause, max_lag }) }),
            }
        };
        let next = if open.is_none() || is_settling { next() } else { None };
        open.into_iter().chain(next).collect()
    }

    async fn perform(self, run: &Run, operator: &Operator<'_>, instance: &Address) -> Result<(), DeploymentError> {
        match self {
            Self::Takeover { former, work: Some(work @ Takeover { cause: Cause::Failure, .. }) } => Box::pin(relieve(run, operator, instance, (&former, work))).await,
            Self::Takeover { former, work } => Box::pin(replace(run, operator, instance, &former, (work, Some(Duration::ZERO)))).await,
            Self::Decision(reason) => Err(refused(instance, reason)),
            Self::Upkeep { returning, is_unproven } => {
                let returned = OptionFuture::from(returning.as_ref().map(|former| Box::pin(bring_back(run, operator, instance, former)))).await.transpose();
                let proven = OptionFuture::from(is_unproven.then(|| Box::pin(prove(run, operator, instance)))).await.transpose();
                both(returned, proven).map(drop)
            }
        }
    }
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = &Operator::connecting(run, document, Some(named), host);
    let state = &run.bounded(async || operator.state().await).await?;
    let turns = join_all(state.services.instances.keys().map(async |name| {
        let address = state.services.address(name);
        let mut failures = Vec::new();
        for due in Due::of(state, named, name, silence(operator, state, name).await) {
            failures.extend(due.perform(run, operator, &address).await.err());
        }
        failures
    }));
    DeploymentError::all(turns.await.into_iter().flatten())
}

async fn replace(run: &Run, operator: &Operator<'_>, instance: &Address, former: &Id<{ Kind::Machine }>, (work, patience): (Option<Takeover>, Option<Duration>)) -> Result<(), DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(instance, "belongs to no named environment"))?;
    let scope = Scope::write([instance.operation(), Address::from(former).operation()]);
    operator
        .claimed(run, scope, format_args!("replace the writer of {instance}"), async |claim| Promoting { run, operator, environment, claim, holding: claim, instance }.perform(work, patience).await)
        .await
}

async fn relieve(run: &Run, operator: &Operator<'_>, instance: &Address, (former, work): (&Id<{ Kind::Machine }>, Takeover)) -> Result<(), DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(instance, "belongs to no named environment"))?;
    let scope = Scope::write([instance.operation(), Address::from(former).operation()]);
    let replacing = operator.claimed(run, scope, format!("replace the writer of {instance}, which does not answer"), async |claim| {
        let promoting = Promoting { run, operator, environment, claim, holding: claim, instance };
        let has_failed = run.bounded(async || promoting.stays_silent(former).await).await?;
        OptionFuture::from(has_failed.then(|| promoting.perform(Some(work), Some(Duration::ZERO)))).await.unwrap_or(Ok(()))
    });
    replacing.await
}

async fn bring_back(run: &Run, operator: &Operator<'_>, instance: &Address, former: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(instance, "belongs to no named environment"))?;
    let scope = Scope::write([instance.operation(), Address::from(former).operation()]);
    operator
        .claimed(run, scope, format_args!("let {instance} on {former} follow"), async |claim| {
            let promoting = Promoting { run, operator, environment, claim, holding: claim, instance };
            promoting.rejoin(promoting.machine(former)?).await
        })
        .await
}

async fn prove(run: &Run, operator: &Operator<'_>, instance: &Address) -> Result<(), DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(instance, "belongs to no named environment"))?;
    let proving = operator.claimed(run, Scope::write([instance.operation()]), format!("prove the quorum of {instance}"), async |claim| {
        let state = claim.current().await?;
        let promoting = Promoting { run, operator, environment, claim, holding: claim, instance };
        let name = promoting.name(&state)?;
        let (writer, recorded) = (state.writer(name)?, state.replication(name).and_then(|replication| replication.quorum.as_ref()));
        let machine = promoting.machine(writer.machine.ok_or_else(|| refused(instance, "writes on no machine"))?)?;
        let client = operator.connections(environment).client(machine, &state).await?;
        let docker = claim.fenced(operator.engine(&client)?);
        let Some(attendance) = Attendance::read(&client.into(), &operator.project, name).await? else { return Ok(()) };
        let (server, policy) = (promoting.target(&docker, writer).postgres()?, attendance.server.membership.policy);
        let enforcing = async |replicating: ReplicationClaim<'_>| {
            let record = async |quorum: &Quorum| Ok::<_, DeploymentError>(replicating.record_quorum(instance, quorum.clone()).await?);
            let enforcing = server.with_session(ADMINISTRATOR, async |connection| Ok::<_, PostgresError>(policy.enforce(recorded, connection, SILENCE, async |_: &str| Ok(()), record).await));
            enforcing.await?.map(drop)
        };
        claim.replicating(&promoting.owners(), enforcing).await
    });
    proving.await
}

// --- [REQUESTS]

pub(crate) async fn promote(run: &Run, operator: &Operator<'_>, instance: &Name, to: Option<Id<{ Kind::Machine }>>, max_lag: Option<u64>) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let address = state.services.address(instance);
    let work = match open(&state, &address) {
        Some(open) => Takeover { max_lag: max_lag.unwrap_or(open.max_lag), ..open.clone() },
        None => requested(operator, &state, instance, to, max_lag).await?,
    };
    let former = work.former.clone();
    Box::pin(replace(run, operator, &address, &former, (Some(work), Some(REJOINING)))).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let is_apart = state.services.member(instance, Some(former.name())).is_ok_and(|server| is_fenced(&state, server) && !writes(&state, server));
    let returning = (is_apart && state.retains_work(former.name())).then(|| Box::pin(bring_back(run, operator, &address, &former)));
    OptionFuture::from(returning).await.unwrap_or(Ok(()))
}

async fn requested(operator: &Operator<'_>, state: &Snapshot, instance: &Name, to: Option<Id<{ Kind::Machine }>>, max_lag: Option<u64>) -> Result<Takeover, DeploymentError> {
    let (address, replication) = (state.services.address(instance), state.replication(instance).ok_or_else(|| super::refused(instance, "has no standby that could take over"))?);
    let former = &replication.writer;
    (to.as_ref() != Some(former)).ok_or_else(|| refused(&address, format!("writes on {former} already")))?;
    let answering = async { sample::<Member>(&operator.docker(Some(former.name()), state).await?, &operator.project.container_name(instance)).await };
    let cause = match (answering.await, to) {
        (Ok(_), to) => Cause::Switchover { to },
        (Err(_), None) => Cause::Failure,
        (Err(silent), Some(_)) => return Err(silent.during("choose a machine. While the writer does not answer, the standby that has the most of its log takes over")),
    };
    let declared = operator.environment.and_then(|named| automatic(standbys(named, &address)?));
    Ok(Takeover { former: former.clone(), cause, max_lag: max_lag.or(declared).unwrap_or_default() })
}

// --- [MACHINES]

pub(crate) fn is_awaited(state: &Snapshot, environment: &Environment, machine: &Id<{ Kind::Machine }>) -> bool {
    replaceable(state, machine.name()).any(|server| {
        let address = server.instance.address(server.name);
        standbys(environment, &address).and_then(automatic).is_some() && lost_since(state, machine).and_then(|since| refusal(state, &address, since)).is_none()
    })
}

pub(crate) async fn vacate(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let state = run.bounded(async || Ok::<_, DeploymentError>(claim.with_current_writers().await?)).await?;
    let written = replaceable(&state, machine.id.name()).map(|server| server.instance.address(server.name)).collect::<Vec<_>>();
    let work = Takeover { former: machine.id.clone(), cause: Cause::Switchover { to: None }, max_lag: 0 };
    let leaving = written.iter().map(async |instance| beside(run, operator, (claim, machine), instance, async |promoting: Promoting<'_>| promoting.leave(work.clone()).await).await);
    Ok(DeploymentError::collected(join_all(leaving).await)?.into_iter().collect())
}

pub(crate) async fn join(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<BTreeMap<Address, String>, DeploymentError> {
    let state = run.bounded(async || Ok::<_, DeploymentError>(claim.with_current_writers().await?)).await?;
    let apart = replicated(&state, machine.id.name()).filter(|server| is_fenced(&state, *server) && !writes(&state, *server)).map(|server| server.instance.address(server.name));
    let joining = apart.map(async |instance| {
        let joined = beside(run, operator, (claim, machine), &instance, async |promoting: Promoting<'_>| promoting.rejoin(machine).await).await?;
        Ok(match joined {
            Vacancy::Ready => None,
            Vacancy::Waiting { reason } => Some((instance, format!("it does not follow the server that writes: {reason}"))),
        })
    });
    Ok(DeploymentError::collected(join_all(joining).await)?.into_iter().flatten().collect())
}

async fn beside(
    run: &Run,
    operator: &Operator<'_>,
    (claim, machine): (&Claim, &Machine),
    instance: &Address,
    work: impl AsyncFnOnce(Promoting<'_>) -> Result<(), DeploymentError>,
) -> Result<Vacancy, DeploymentError> {
    let environment = operator.environment.ok_or_else(|| refused(instance, "belongs to no named environment"))?;
    let holding = match claim.beside(BTreeSet::from([instance.operation()])).await {
        Err(held @ StateFailure::Held { .. }) => return Ok(Vacancy::Waiting { reason: held.to_string() }),
        claimed => claimed?,
    };
    let worked = Box::pin(work(Promoting { run, operator, environment, claim, holding: &holding, instance })).await;
    match DeploymentError::contained(holding.finish(worked).await)? {
        Ok(()) => Ok(Vacancy::Ready),
        Err(failure) => Ok(Vacancy::Waiting { reason: format!("{instance} on {}: {}", machine.id, Report::new(failure)) }),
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

fn open<'state>(state: &'state Snapshot, instance: &Address) -> Option<&'state Takeover> { Takeover::work(&state.record(&instance.operation())?.open()?.work) }

fn is_unproven(replication: &Replication, standbys: Standbys) -> bool {
    let is_weaker = |quorum: &Quorum| quorum.timeline() != replication.timeline || quorum.policy().synchronous() < usize::from(standbys.synchronous);
    !replication.failovers.is_empty() && replication.quorum.as_ref().is_none_or(is_weaker)
}

fn elapsed(since: Timestamp, at: Timestamp) -> Duration { Duration::try_from(at.duration_since(since)).unwrap_or_default() }

fn lost_since(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Option<Timestamp> { Some(state.record(&Address::from(machine).operation())?.open()?.at) }

fn refusal<'state>(state: &'state Snapshot, instance: &Address, since: Timestamp) -> Option<&'state str> {
    let ended = state.record(&instance.operation())?.last()?.outcome.as_ref().filter(|outcome| outcome.at >= since)?;
    ended.result.as_ref().err().map(String::as_str)
}

fn is_fenced(state: &Snapshot, server: MemberRecord<'_>) -> bool {
    let address = |on: &Id<{ Kind::Machine }>| server.instance.address(server.name).child(Segment::Machine(on.name().clone()));
    server.machine.is_some_and(|on| state.condition(on.name()).is_some_and(|condition| condition.fences.contains_key(&address(on))))
}

fn member_name(server: MemberRecord<'_>) -> Option<MemberName> { server.member.slot.as_deref()?.parse().ok() }

fn replicated<'state>(state: &'state Snapshot, machine: &Name) -> impl Iterator<Item = MemberRecord<'state>> {
    let replicated = state.services.instances.keys().filter(|name| state.services.members(name).nth(1).is_some());
    replicated.flat_map(|name| state.services.members(name)).filter(move |server| server.machine.map(Id::name) == Some(machine))
}

fn replaceable<'state>(state: &'state Snapshot, machine: &Name) -> impl Iterator<Item = MemberRecord<'state>> {
    let follows = move |other: &MemberRecord<'_>| other.member.slot.is_some() && other.machine.is_some_and(|on| state.retains_work(on.name()));
    replicated(state, machine).filter(move |server| writes(state, *server) && state.services.members(server.name).any(|other| other.machine != server.machine && follows(&other)))
}

fn writes(state: &Snapshot, server: MemberRecord<'_>) -> bool { state.writer(server.name).is_ok_and(|writer| writer.machine == server.machine) }

async fn sample<T: Sample>(docker: &Docker, container: &str) -> Result<T, DeploymentError> {
    let silent = |_| Err(DeploymentError::reported(FailureClass::Unavailable, format!("does not answer within {ANSWER:?}")));
    timeout(ANSWER, async { Ok(docker::sample::<T>(docker, container).await?) }).await.unwrap_or_else(silent)
}

async fn silence(operator: &Operator<'_>, state: &Snapshot, name: &Name) -> Option<Silence> {
    let (writer, container) = (&state.replication(name)?.writer, operator.project.container_name(name));
    let answering = async |on: &Id<{ Kind::Machine }>| {
        let docker = operator.docker(Some(on.name()), state).await.ok()?;
        let answered = docker.container(&container).await;
        answered.is_ok().then_some(docker)
    };
    let reach = async |on: &Id<{ Kind::Machine }>| timeout(SILENCE, answering(on)).await.ok().flatten();
    let others = state.services.members(name).filter(|server| server.member.slot.is_some()).filter_map(|server| server.machine);
    let others = others.filter(|on| *on != writer && state.retains_work(on.name())).collect::<Vec<_>>();
    let is_replaceable = state.retains_work(writer.name()) && !others.is_empty();
    let docker = OptionFuture::from(is_replaceable.then(|| reach(writer))).await.flatten()?;
    if sample::<Member>(&docker, &container).await.is_ok() {
        return None;
    }
    let contacts = join_all(others.into_iter().map(async |on| sample::<Contact>(&reach(on).await?, &container).await.ok()?.silence()));
    let (youngest, at) = (contacts.await.into_iter().flatten().min()?, Timestamp::now());
    Some(Silence { since: at - youngest, at })
}

fn waiting(stage: TakeoverStage, reason: &(impl ToString + ?Sized)) -> Turn { Next::Wait { stage, until: Until::After(PAUSE), reason: reason.to_string() } }
