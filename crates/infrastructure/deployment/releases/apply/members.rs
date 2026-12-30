use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use tokio::time::{Instant, sleep};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, ReplicatedServer};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::replication::{DefaultLimits, LimitChange, Member, MemberName, Mode, Policy, Quorum, StandbyLogin};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::records::Fingerprint;

use super::Deploying;
use super::hosts::Runtime;
use crate::continuity;
use crate::errors::{both, refused};
use crate::host::ownership::ServiceRole;
use crate::services::ServiceTarget;
use crate::services::members::{Attendance, Attended, Limits, Members, Seat, dismiss};
use crate::services::ports::{Installing, Operations};
use crate::state::Snapshot;
use crate::state::record::{self, Location, Login, MemberDuty};
use crate::state::replication::ReplicationClaim;
use crate::state::volumes::stamp;
use crate::state::work::Infrastructure;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL: Duration = Duration::from_secs(1);

const PATIENCE: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

struct Replicating<'step, 'run> {
    deploying: &'step Deploying<'run>,
    instance: &'step Instance<Hosting>,
    owners: BTreeSet<Address>,
    deadline: Instant,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    pub(super) async fn replicate(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let deadline = Instant::now() + step.remaining()?.saturating_sub(PATIENCE);
        let settled = |on: &Id<{ Kind::Machine }>| step.settle_part(&instance.address().child(Segment::Machine(on.name().clone())), Ok(Outputs::default()));
        Replicating { deploying: self, instance, owners: BTreeSet::from([instance.address()]), deadline }.converge(&settled).await
    }
}

impl Replicating<'_, '_> {
    async fn converge(&self, settled: &impl Fn(&Id<{ Kind::Machine }>)) -> Result<(), DeploymentError> {
        self.issue_credentials().await?;
        let state = self.current().await?;
        let writer = &self.writer(&state)?;
        OptionFuture::from(state.replication(self.instance.name()).is_none().then(|| self.found(writer))).await.transpose()?;
        let state = self.current().await?;
        if !self.has_data(&state, writer) {
            self.enroll(writer, true).await?;
            self.write(writer).await?;
        }
        self.issue_logins(writer).await?;

        // --- [STANDBYS]

        let state = self.current().await?;
        let (following, joining): (Vec<_>, Vec<_>) = self.standbys(&state, writer).partition(|on| self.has_data(&state, on));
        for on in &following {
            self.follow(on, writer).await?;
            settled(on);
        }
        let state = self.current().await?;
        let is_unencrypted = !joining.is_empty() && self.members(&state, |members| members.lacks_certificate(writer));
        OptionFuture::from(is_unencrypted.then(|| self.write(writer))).await.transpose()?;
        let joined = join_all(joining.iter().map(async |on| self.follow(on, writer).await.map(|()| settled(on)))).await;
        DeploymentError::all(joined.into_iter().filter_map(Result::err))?;

        // --- [CLUSTER]

        self.write(writer).await?;
        for on in following.iter().chain(&joining) {
            self.settle(on, Mode::Following).await?;
        }
        self.enforce(writer).await?;
        self.lower_limits(writer).await?;
        self.release().await?;
        OptionFuture::from(self.instance.hosting.sole_machine().map(|on| self.stand_alone(on))).await.transpose()?;
        settled(writer);
        Ok(())
    }

    // --- [CLUSTER]

    fn writer(&self, state: &Snapshot) -> Result<Id<{ Kind::Machine }>, DeploymentError> {
        let recorded = state.replication(self.instance.name()).map(|replication| &replication.writer);
        match recorded.or_else(|| state.writer_of(self.instance)) {
            Some(writer) if state.is_down(writer.name()) => {
                let reason = format!("{} writes on {writer}, which is lost or off. Apply again once another member has taken over or that machine is back", self.instance.address());
                Err(DeploymentError::reported(FailureClass::Unavailable, reason))
            }
            Some(writer) if !self.instance.hosting.runs_on(writer.name()) =>
                Err(refused(&self.instance.address(), format!("writes on {writer}, and its placement leaves that machine out. Name it in the placement rule of the instance"))),
            writer => writer.cloned().ok_or_else(|| refused(&self.instance.address(), "has no machine")),
        }
    }

    fn standbys<'state>(&'state self, state: &'state Snapshot, writer: &'state Id<{ Kind::Machine }>) -> impl Iterator<Item = &'state Id<{ Kind::Machine }>> {
        let is_fenced = |on: &Id<{ Kind::Machine }>| state.condition(on.name()).is_some_and(|condition| condition.fences.contains_key(&self.address(on)));
        let is_reached = |on: &Id<{ Kind::Machine }>| self.runtime(on).is_ok();
        self.instance.hosting.machines().filter(move |on| *on != writer && is_reached(on) && !is_fenced(on))
    }

    async fn found(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let Deploying { claim, .. } = self.deploying;
        let founding = claim.replicating(&self.owners, async |replicating| {
            let installing = self.place(writer, Limits::Default(BTreeMap::new()), true).await?;
            self.runtime(writer)?.docker.launch(&self.server()).await?;
            self.record(installing, writer, Some(replicating)).await
        });
        founding.await
    }

    async fn write(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let Deploying { claim, deployment, .. } = self.deploying;
        let DefaultLimits(limits) = docker::sample::<DefaultLimits>(&self.runtime(writer)?.docker, &self.server()).await.unwrap_or_default();
        let installing = claim.replicating(&self.owners, async |_| self.place(writer, Limits::Default(limits), true).await).await?;
        self.settle(writer, Mode::Writing).await?;
        self.record(installing, writer, None).await?;
        let state = self.current().await?;
        let archived = deployment.artifacts.archiving.get(self.instance.name()).map(|archiving| Ok::<_, DeploymentError>((self.target(&state, writer)?, archiving))).transpose()?;
        continuity::archiving::prepare(&self.deploying.operator, self.deploying.named, archived).await
    }

    async fn enforce(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let address = self.instance.address();
        let enforcing = self.deploying.claim.replicating(&self.owners, async |replicating| {
            let state = self.current().await?;
            let policy = self.members(&state, |members| members.policy(writer))?;
            let recorded = state.replication(self.instance.name()).and_then(|replication| replication.quorum.as_ref());
            let configure = async |_: &str| self.attend(writer, Some(policy.clone())).await.map(drop);
            let record = async |quorum: &Quorum| Ok(replicating.record_quorum(&address, quorum.clone()).await?);
            let server = self.target(&state, writer)?.postgres()?;
            let enforced = server.with_session(ADMINISTRATOR, async |connection| Ok::<_, PostgresError>(policy.clone().enforce(recorded, connection, PATIENCE, configure, record).await));
            Box::pin(enforced).await?.map(drop)
        });
        enforcing.await
    }

    async fn lower_limits(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        while let Some(change) = self.limit_change(writer).await? {
            match change {
                LimitChange::Restart { member, .. } => {
                    let state = self.current().await?;
                    let on = self.standbys(&state, writer).find(|on| self.members(&state, |members| members.name(on.name())).is_ok_and(|name| name == member));
                    let on = on.ok_or_else(|| refused(&self.instance.address(), format!("has no standby `{member}` to restart with other limits")))?;
                    self.follow(on, writer).await?;
                }
                LimitChange::Wait { member } => {
                    let reason = || format!("{}: `{member}` has yet to replay what its writer wrote before its limits can fall. Apply again once it has", self.instance.address());
                    (Instant::now() < self.deadline).ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, reason()))?;
                    sleep(INTERVAL).await;
                }
            }
        }
        Ok(())
    }

    async fn limit_change(&self, writer: &Id<{ Kind::Machine }>) -> Result<Option<LimitChange>, DeploymentError> {
        let state = self.current().await?;
        let wanted = self.sample(writer).await?;
        let answers = join_all(self.standbys(&state, writer).map(async |on| Ok::<_, DeploymentError>((self.members(&state, |members| members.name(on.name()))?, self.sample(on).await)))).await;
        let limits = wanted.limits.clone();
        let own = (self.members(&state, |members| members.name(writer.name()))?, Ok(wanted));
        Ok(LimitChange::next(&limits, &answers.into_iter().chain([Ok(own)]).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?))
    }

    // --- [MEMBERS]

    async fn follow(&self, on: &Id<{ Kind::Machine }>, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let limits = self.sample(writer).await?.limits;
        let installing = self.deploying.claim.replicating(&self.owners, async |_| self.place(on, Limits::Least(limits), true).await).await?;
        self.settle(on, Mode::Following).await?;
        self.record(installing, on, None).await?;
        self.enroll(on, true).await
    }

    async fn place(&self, on: &Id<{ Kind::Machine }>, limits: Limits, is_member: bool) -> Result<Installing, DeploymentError> {
        let (deploying, address) = (self.deploying, self.instance.address());
        let (host, runtime, state) = (deploying.host(on.name())?, self.runtime(on)?, self.current().await?);
        let (services, refusals) = deploying.services(host);
        DeploymentError::all(refusals.into_iter().filter(|(owner, _)| *owner == address).map(|(_, error)| error))?;
        let seat = is_member.then(|| {
            let membership = self.members(&state, |members| members.membership(on, members.policy_with_data(on)?, None))?;
            Ok::<_, DeploymentError>(Seat { membership, limits })
        });
        let services = services.select(|owner| *owner == address).seated(seat.transpose()?.as_ref());
        let operations = deploying.drawn(host, &services, &BTreeSet::new(), (Some(&self.owners), &BTreeSet::new()), deploying.kept_units()).await?;
        let operations = Operations { plan: operations.plan.without_removals(), ..operations };
        let Operations { plan, mut instances, unread, .. } = operations.of(|owner| *owner == address)?;
        DeploymentError::all(unread.into_iter().map(|(_, error)| error))?;

        // --- [REPLACEMENT]

        let server = self.server();
        let is_replaced = plan.steps.iter().flat_map(|step| step.change.members()).any(|member| member.predecessor.is_some() && member.spec.name == server);
        let machine = Machine::from(runtime.connection.clone());
        let attendance = OptionFuture::from(is_replaced.then(|| Attendance::read(&machine, &deploying.operator.project, self.instance.name()))).await.transpose()?.flatten();
        if let Some(attendance) = &attendance {
            OptionFuture::from((self.writer(&state)? == *on).then(|| self.require_followers(&state, on))).await.transpose()?;
            attendance.pause(machine.clone()).await?;
        }
        let applied = runtime.docker.apply_plan(plan, deploying.bound).await.map(drop).map_err(DeploymentError::from);
        let resumed = OptionFuture::from(attendance.map(|_| self.attend(on, None))).await.transpose().map(drop);
        both(applied, resumed)?;
        stamp(deploying.claim, &runtime.docker, Some(on.name())).await?;
        instances.remove(&address).ok_or_else(|| refused(&self.address(on), "has nothing to install"))
    }

    async fn attend(&self, on: &Id<{ Kind::Machine }>, policy: Option<Policy>) -> Result<(Fingerprint, bool), DeploymentError> {
        let (state, runtime, project) = (self.current().await?, self.runtime(on)?, &self.deploying.operator.project);
        let is_fenced = state.condition(on.name()).is_some_and(|condition| condition.fences.contains_key(&self.address(on)));
        (!is_fenced).ok_or_else(|| refused(&self.address(on), "is fenced, as another server took its place"))?;
        let (destination, version) = runtime.installed.as_ref().ok_or_else(|| refused(&on.into(), "has no engine that could attend its server"))?;
        let machine = Machine::from(runtime.connection.clone());
        let is_writer = self.writer(&state)? == *on;
        let installed = OptionFuture::from((is_writer && policy.is_none()).then(|| Attendance::read(&machine, project, self.instance.name()))).await.transpose()?.flatten();
        let policy = policy.or_else(|| installed.map(|installed| installed.server.membership.policy));
        let stanza = self.deploying.deployment.artifacts.archiving.get(self.instance.name()).map(|archiving| archiving.stanza.clone());
        let (membership, is_replaceable) = self.members(&state, |members| {
            let policy = policy.map_or_else(|| if is_writer { members.policy_with_data(on) } else { members.policy(on) }, Ok)?;
            Ok::<_, DeploymentError>((members.membership(on, policy, stanza)?, !is_writer && !members.votes(on, &self.writer(&state)?)?))
        })?;
        let container = self.target(&state, on)?.postgres()?.container();
        let attendance = Attendance { server: ReplicatedServer::new(&container, membership), is_replaceable };
        let settings = attendance.install(machine, &destination.home, version).await?;
        let duty = Some(MemberDuty { settings, engine: version.clone() });
        let recorded = state.services.member(self.instance.name(), Some(on.name())).ok().and_then(|server| server.member.duty.as_ref());
        OptionFuture::from((recorded != duty.as_ref()).then(|| self.revise(on, |member| member.duty = duty))).await.transpose()?;
        Ok((settings, is_replaceable))
    }

    async fn settle(&self, on: &Id<{ Kind::Machine }>, expected: Mode) -> Result<(), DeploymentError> {
        let (settings, is_replaceable) = self.deploying.claim.replicating(&self.owners, async |_| self.attend(on, None).await).await?;
        let (machine, project) = (Machine::from(self.runtime(on)?.connection.clone()), &self.deploying.operator.project);
        let (mut failing, mut pending) = (None::<(String, Instant)>, "starts".to_owned());
        while Instant::now() < self.deadline {
            let attended = Attended::read(&machine, project, self.instance.name()).await?.filter(|attended| attended.settings == settings);
            let failure = match attended.map(|attended| attended.turn) {
                None => None,
                Some(Err(reason)) => {
                    pending.clone_from(&reason);
                    Some(reason)
                }
                Some(Ok(turn)) if turn.is_settled(expected) => return Ok(()),
                Some(Ok(turn)) if turn.lacks_data() && !is_replaceable && expected == Mode::Writing =>
                    return Err(refused(&self.address(on), "has lost the data it wrote. One of its standbys has to take its place")),
                Some(Ok(turn)) if turn.lacks_data() && !is_replaceable => {
                    self.expel(on).await?;
                    return Box::pin(self.settle(on, expected)).await;
                }
                Some(Ok(turn)) => {
                    pending = if turn.lacks_data() { "copies the data of its writer".to_owned() } else { turn.to_string() };
                    None
                }
            };
            failing = failure.map(|reason| failing.filter(|(known, _)| *known == reason).unwrap_or_else(|| (reason, Instant::now())));
            failing.as_ref().is_none_or(|(_, since)| since.elapsed() < PATIENCE).ok_or_else(|| refused(&self.address(on), format!("does not start: {pending}")))?;
            sleep(INTERVAL).await;
        }
        Err(DeploymentError::reported(FailureClass::Unavailable, format!("{} {pending}. Its machine goes on with that by itself. Apply again once it is done", self.address(on))))
    }

    async fn require_followers(&self, state: &Snapshot, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let others = self.instance.hosting.machines().filter(|on| *on != writer && self.has_data(state, on));
        let silent = join_all(others.map(async |on| self.sample(on).await.err().map(|error| error.at(self.address(on))))).await;
        DeploymentError::all(silent.into_iter().flatten()).map_err(|error| error.during("restart the writer, which would wait for all of its standbys afterwards"))
    }

    // --- [DEPARTURES]

    async fn expel(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let expelling = self.deploying.claim.replicating(&self.owners, async |replicating| {
            self.withdraw_vote(on, replicating).await?;
            self.enroll(on, false).await
        });
        expelling.await
    }

    async fn withdraw_vote(&self, on: &Id<{ Kind::Machine }>, replicating: ReplicationClaim<'_>) -> Result<(), DeploymentError> {
        let state = self.current().await?;
        let name = self.members(&state, |members| members.name(on.name()))?;
        let (address, quorum) = (self.instance.address(), state.replication(self.instance.name()).and_then(|replication| Some(replication.quorum.as_ref()?.without(&name))));
        Ok(OptionFuture::from(quorum.map(|quorum| replicating.record_quorum(&address, quorum))).await.unwrap_or(Ok(()))?)
    }

    async fn release(&self) -> Result<(), DeploymentError> {
        let state = self.current().await?;
        let members = state.services.members(self.instance.name()).filter_map(|server| Some((server.machine?, server.member.slot.as_deref()?)));
        let (staying, leaving): (Vec<_>, Vec<_>) = members.filter(|(on, _)| self.runtime(on).is_ok()).partition(|(on, _)| self.instance.hosting.runs_on(on.name()));
        for (on, slot) in leaving {
            let releasing = self.deploying.claim.replicating(&self.owners, async |_| {
                self.end(on).await?;
                let slot = slot.parse::<MemberName>().map_err(|error| DeploymentError::foreign(FailureClass::Defect, error))?;
                let released = join_all(staying.iter().map(async |(on, _)| Ok::<_, DeploymentError>(self.target(&state, on)?.postgres()?.release_wal(&slot).await?))).await;
                DeploymentError::all(released.into_iter().filter_map(Result::err))?;
                self.enroll(on, false).await
            });
            releasing.await?;
        }
        Ok(())
    }

    async fn end(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (runtime, project) = (self.runtime(on)?, &self.deploying.operator.project);
        dismiss(runtime.connection.clone().into(), project, self.instance.name()).await?;
        let units = [ServiceRole::Server, ServiceRole::Pooler].map(|role| role.container_name(project, self.instance.name()));
        for unit in units {
            runtime.remove(project, &unit, self.deploying.bound).await?;
        }
        Ok(())
    }

    async fn stand_alone(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let standing = self.deploying.claim.replicating(&self.owners, async |replicating| {
            dismiss(self.runtime(on)?.connection.clone().into(), &self.deploying.operator.project, self.instance.name()).await?;
            self.enroll(on, false).await?;
            let installing = self.place(on, Limits::Default(BTreeMap::new()), false).await?;
            self.record(installing, on, Some(replicating)).await
        });
        standing.await
    }

    // --- [RECORDS]

    async fn issue_credentials(&self) -> Result<(), DeploymentError> {
        let issuing = self.deploying.claim.update(|next| {
            next.services.instances.entry(self.instance.name().clone().into()).or_default().credentials.admit_members();
            Ok::<_, DeploymentError>(())
        });
        issuing.await
    }

    async fn issue_logins(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let state = self.current().await?;
        let target = self.target(&state, writer)?;
        let (server, credentials) = (target.postgres()?, &target.stored.instance.credentials);
        let replication = credentials.replication.as_ref().map(|Login { user, password, .. }| StandbyLogin { user: user.clone(), password: password.clone() });
        OptionFuture::from(replication.as_ref().map(|login| server.issue_replication_login(login))).await.transpose()?;
        OptionFuture::from(credentials.router.as_ref().map(|Login { user, password, .. }| server.issue_router_login(user, password))).await.transpose()?;
        Ok(())
    }

    async fn record(&self, installing: Installing, on: &Id<{ Kind::Machine }>, replicating: Option<ReplicationClaim<'_>>) -> Result<(), DeploymentError> {
        let Deploying { claim, .. } = self.deploying;
        installing.record((&self.runtime(on)?.docker, &self.deploying.operator.project, self.deploying.bound), claim, replicating).await
    }

    async fn enroll(&self, on: &Id<{ Kind::Machine }>, has_data: bool) -> Result<(), DeploymentError> {
        let state = self.current().await?;
        let slot = has_data.then(|| self.members(&state, |members| members.name(on.name()))).transpose()?;
        let enrolling = self.revise(on, |member| {
            member.slot = slot.map(|name| name.to_string());
            drop(member.duty.take_if(|_| !has_data));
        });
        enrolling.await
    }

    async fn revise(&self, on: &Id<{ Kind::Machine }>, change: impl FnOnce(&mut record::Member)) -> Result<(), DeploymentError> {
        let revising = self.deploying.claim.update(|next| {
            if let Some(member) = next.services.instances.get_mut(self.instance.name()).and_then(|held| held.members.get_mut(&Location::from(Some(on)))) {
                change(member);
            }
            Ok::<_, DeploymentError>(())
        });
        revising.await
    }

    // --- [READING]

    async fn current(&self) -> Result<Arc<Snapshot>, DeploymentError> { Ok(self.deploying.claim.current().await?) }

    async fn sample(&self, on: &Id<{ Kind::Machine }>) -> Result<Member, DeploymentError> { Ok(docker::sample::<Member>(&self.runtime(on)?.docker, &self.server()).await?) }

    fn members<T>(&self, state: &Snapshot, read: impl FnOnce(Members<'_>) -> T) -> T { read(Members::new(self.instance, &self.deploying.connectivity_with(state, |_| None))) }

    fn has_data(&self, state: &Snapshot, on: &Id<{ Kind::Machine }>) -> bool { state.services.member(self.instance.name(), Some(on.name())).is_ok_and(|server| server.member.slot.is_some()) }

    fn runtime(&self, on: &Id<{ Kind::Machine }>) -> Result<&Runtime, DeploymentError> { self.deploying.host(on.name())?.ready() }

    fn target<'state>(&'state self, state: &'state Snapshot, on: &'state Id<{ Kind::Machine }>) -> Result<ServiceTarget<'state>, DeploymentError> {
        let stored = state.services.member(self.instance.name(), Some(on.name()))?;
        Ok(ServiceTarget { docker: &self.runtime(on)?.docker, project: &self.deploying.operator.project, stored, bound: self.deploying.bound })
    }

    fn server(&self) -> String { ServiceRole::Server.container_name(&self.deploying.operator.project, self.instance.name()) }

    fn address(&self, on: &Id<{ Kind::Machine }>) -> Address { self.instance.address().child(Segment::Machine(on.name().clone())) }
}
