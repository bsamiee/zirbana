use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use tokio::time::{Instant, sleep};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::projects::plan::at_once;
use zirbana_machine::Machine;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, ReplicatedServer};
use zirbana_postgres::installation::ADMINISTRATOR;
use zirbana_postgres::replication::{Member, MemberName, Mode, Policy, Quorum, Role, Standby};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::records::Fingerprint;

use super::Deploying;
use super::hosts::Runtime;
use crate::application::Platform;
use crate::errors::{both, refused};
use crate::host::ownership::ServiceRole;
use crate::machines::daemons::UnitName;
use crate::services::ServiceTarget;
use crate::services::hosts::Services;
use crate::services::members::{Attendance, Attended, Members};
use crate::services::operations::{Installing, OperationPart, Operations};
use crate::state::logins::MemberCredentials;
use crate::state::record::{self, Location, MemberDuty};
use crate::state::volumes::stamp;
use crate::state::work::Infrastructure;
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass, during};

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL: Duration = Duration::from_secs(1);

const PATIENCE: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

struct Replicating<'step, 'run> {
    deploying: &'step Deploying<'run>,
    instance: &'step Instance<Hosting>,
    deadline: Instant,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Deploying<'_> {
    pub(super) async fn replicate(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let deadline = Instant::now() + step.remaining()?.saturating_sub(PATIENCE);
        let settled = |on: &Id<{ Kind::Machine }>| step.settle_part(&instance.address().child(Segment::Machine(on.name().clone())), Ok(Outputs::default()));
        Replicating { deploying: self, instance, deadline }.converge(&settled).await
    }
}

impl Replicating<'_, '_> {
    async fn converge(&self, settled: &impl Fn(&Id<{ Kind::Machine }>)) -> Result<(), DeploymentError> {
        let name = self.instance.name();
        self.deploying.claimed.claim.update(|next| _ = next.services.instances.entry(name.clone().into()).or_default().member_logins.get_or_insert_with(MemberCredentials::generate)).await?;

        // --- [WRITER]

        let state = self.current().await?;
        let writer = &self.writer(&state)?;
        if state.replication(name).is_none() {
            let founding = self.replicating(async |replicating| {
                let installing = self.place(writer, true).await?;
                self.runtime(writer)?.docker.launch(&self.server()).await?;
                self.record(installing, writer, Some(replicating)).await
            });
            founding.await?;
        }
        if !self.has_data(&*self.current().await?, writer) {
            self.enroll(writer).await?;
            self.write(writer).await?;
        }
        let state = self.current().await?;
        let target = self.target(&state, writer)?;
        let server = target.postgres()?;
        for login in target.stored.member_logins()?.services() {
            server.issue_service_login(login).await?;
        }

        // --- [STANDBYS]

        let state = self.current().await?;
        let (following, joining): (Vec<_>, Vec<_>) = self.standbys(&state, writer).partition(|on| self.has_data(&state, on));
        for on in &following {
            self.follow(on).await?;
            settled(on);
        }
        let state = self.current().await?;
        let is_unencrypted = !joining.is_empty() && self.members(&state, |members| members.lacks_certificate(writer));
        OptionFuture::from(is_unencrypted.then(|| self.write(writer))).await.transpose()?;
        let joined = join_all(joining.iter().map(async |on| self.follow(on).await.map(|()| settled(on)))).await;
        DeploymentError::collected::<_, ()>(joined)?;

        // --- [CLUSTER]

        self.write(writer).await?;
        for on in following.iter().chain(&joining) {
            self.settle(on, Mode::Following).await?;
        }
        self.enforce(writer).await?;
        self.lower_limits(writer).await?;
        self.release().await?;
        let standing_alone = self.instance.hosting.sole_machine().map(|on| {
            self.replicating(async |replicating| {
                UnitName::Member(name.to_string()).dismiss(self.runtime(on)?.connection.clone().into(), &self.deploying.claimed.project).await?;
                self.withdraw(on).await?;
                let installing = self.place(on, false).await?;
                self.record(installing, on, Some(replicating)).await
            })
        });
        OptionFuture::from(standing_alone).await.transpose()?;
        settled(writer);
        Ok(())
    }

    // --- [CLUSTER]

    fn writer(&self, state: &Snapshot) -> Result<Id<{ Kind::Machine }>, DeploymentError> {
        let recorded = state.replication(self.instance.name()).map(|replication| &replication.writer);
        match recorded.or_else(|| state.writer_of(self.instance)) {
            Some(writer) if state.target(writer.name()).is_down() => {
                let reason = format!("{} writes on {writer}, which is lost or off. Apply again once another member has taken over or that machine is back", self.instance.address());
                Err(DeploymentError::reported(FailureClass::Unavailable, reason))
            }
            Some(writer) if !self.instance.hosting.runs_on(writer.name()) =>
                Err(refused(&self.instance.address(), format!("writes on {writer}, and its placement leaves that machine out. Name it in the placement rule of the instance"))),
            writer => writer.cloned().ok_or_else(|| refused(&self.instance.address(), "has no machine")),
        }
    }

    fn standbys<'state>(&'state self, state: &'state Snapshot, writer: &'state Id<{ Kind::Machine }>) -> impl Iterator<Item = &'state Id<{ Kind::Machine }>> {
        let is_fenced = |on: &Id<{ Kind::Machine }>| state.condition(on.name()).fences.contains_key(&self.address(on));
        let is_reached = |on: &Id<{ Kind::Machine }>| self.runtime(on).is_ok();
        self.instance.hosting.machines().filter(move |on| *on != writer && is_reached(on) && !is_fenced(on))
    }

    async fn write(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let Deploying { claimed, deployment, .. } = self.deploying;
        let installing = self.replicating(async |_| self.place(writer, true).await).await?;
        self.settle(writer, Mode::Writing).await?;
        self.record(installing, writer, None).await?;
        let state = self.current().await?;
        let archived = deployment.artifacts.archiving.get(self.instance.name()).map(|archiving| Ok::<_, DeploymentError>((self.target(&state, writer)?, archiving))).transpose()?;
        claimed.prepare_archives(archived).await
    }

    async fn enforce(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let address = self.instance.address();
        let enforcing = self.replicating(async |replicating| {
            let state = self.current().await?;
            let policy = self.members(&state, |members| members.policy(writer))?;
            let recorded = state.replication(self.instance.name()).and_then(|replication| replication.quorum.as_ref());
            let configure = async |_: &str| self.attend(writer, Some(policy.clone())).await.map(drop);
            let record = async |quorum: &Quorum| Ok(replicating.record_quorum(&address, quorum.clone()).await?);
            let server = self.target(&state, writer)?.postgres()?;
            let enforced = server.with_cluster(ADMINISTRATOR, async |connection| Ok::<_, PostgresError>(policy.clone().enforce(recorded, connection, PATIENCE, configure, record).await));
            Box::pin(enforced).await?.map(drop)
        });
        enforcing.await
    }

    async fn lower_limits(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (state, Member { limits, position, .. }) = (self.current().await?, self.sample(writer).await?);
        let is_equal = |member: &Member| member.limits == limits;
        let has_replayed = |member: &Member| matches!(member.role, Role::Standby(Standby { replayed, .. }) if replayed >= position.lsn);
        for on in self.standbys(&state, writer) {
            self.until(on, "has yet to replay what its writer wrote before its limits can fall", |member| is_equal(member) || has_replayed(member)).await?;
            let restarting = self.replicating(async |_| {
                let member = self.sample(on).await?;
                let stopping = (!is_equal(&member) && has_replayed(&member)).then_some(&self.runtime(on)?.docker);
                Ok(OptionFuture::from(stopping.map(async |docker| docker.stop(&self.server()).await)).await.transpose()?)
            });
            restarting.await?;
            self.until(on, "does not run with the limits of its writer yet", is_equal).await?;
        }
        Ok(())
    }

    // --- [MEMBERS]

    async fn follow(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let installing = self.replicating(async |_| self.place(on, true).await).await?;
        self.settle(on, Mode::Following).await?;
        self.record(installing, on, None).await?;
        self.enroll(on).await
    }

    async fn place(&self, on: &Id<{ Kind::Machine }>, is_member: bool) -> Result<Installing, DeploymentError> {
        let (deploying, claimed, address) = (self.deploying, &self.deploying.claimed, self.instance.address());
        let (host, runtime, state) = (deploying.host(on.name())?, self.runtime(on)?, self.current().await?);
        let membership = is_member.then(|| self.members(&state, |members| members.membership(on, members.policy_with_data(on)?, None)));
        let requests = deploying.requests(host).filter(|request| request.source.address() == address);
        let services = Services { membership: membership.transpose()?, ..deploying.services(host, requests)? };
        let observed = runtime.docker.observe().await?;
        let operations = services.operations(claimed.claim.into(), &observed, &BTreeSet::new(), |owner| *owner == address).await?;
        let Operations { plan, mut parts } = operations.of(|owner| *owner == address)?;
        let (plan, OperationPart { server: installing, failures, .. }) = (plan.without_removals(), parts.remove(&address).unwrap_or_default());
        DeploymentError::all(failures)?;

        // --- [REPLACEMENT]

        let is_replaced = plan.replacement(&self.server()).is_some();
        let machine = Machine::from(runtime.connection.clone());
        let attendance = OptionFuture::from(is_replaced.then(|| Attendance::read(&machine, &claimed.project, self.instance.name()))).await.transpose()?.flatten();
        if let Some(attendance) = &attendance {
            OptionFuture::from((self.writer(&state)? == *on).then(|| self.require_followers(&state, on))).await.transpose()?;
            attendance.pause(machine.clone()).await?;
        }
        let applied = runtime.docker.apply(plan, at_once).await.into_result().map(drop).map_err(DeploymentError::from);
        let resumed = OptionFuture::from(attendance.map(|_| self.attend(on, None))).await.transpose().map(drop);
        both(applied, resumed)?;
        stamp(claimed.claim, &runtime.docker, Some(on.name())).await?;
        installing.ok_or_else(|| refused(&self.address(on), "has nothing to install"))
    }

    async fn attend(&self, on: &Id<{ Kind::Machine }>, policy: Option<Policy>) -> Result<(Fingerprint, bool), DeploymentError> {
        let (state, runtime, project) = (self.current().await?, self.runtime(on)?, &self.deploying.claimed.project);
        let is_fenced = state.condition(on.name()).fences.contains_key(&self.address(on));
        (!is_fenced).ok_or_else(|| refused(&self.address(on), "is fenced, as another server took its place"))?;
        let version = runtime.installed.as_ref().ok_or_else(|| refused(&on.into(), "has no engine that could attend its server"))?;
        let (connection, facts) = self.deploying.host(on.name())?.reported()?;
        let machine = Machine::from(connection.clone());
        let is_writer = self.writer(&state)? == *on;
        let installed = OptionFuture::from((is_writer && policy.is_none()).then(|| Attendance::read(&machine, project, self.instance.name()))).await.transpose()?.flatten();
        let policy = policy.or_else(|| installed.map(|installed| installed.server.membership.policy));
        let stanza = self.deploying.deployment.artifacts.archiving.get(self.instance.name()).map(|archiving| archiving.stanza.clone());
        let (membership, nonvoter) = self.members(&state, |members| {
            let policy = policy.map_or_else(|| if is_writer { members.policy_with_data(on) } else { members.policy(on) }, Ok)?;
            let nonvoter = if is_writer { None } else { members.nonvoter(on, &self.writer(&state)?)? };
            Ok::<_, DeploymentError>((members.membership(on, policy, stanza)?, nonvoter))
        })?;
        let container = self.target(&state, on)?.postgres()?.container();
        let (is_replaceable, attendance) = (nonvoter.is_some(), Attendance { server: ReplicatedServer::new(&container, membership), nonvoter });
        let settings = attendance.install(machine, &facts.home, version).await?;
        let duty = Some(MemberDuty { settings, engine: version.clone() });
        let recorded = state.services.member(self.instance.name(), Some(on.name())).ok().and_then(|server| server.member.duty.as_ref());
        OptionFuture::from((recorded != duty.as_ref()).then(|| self.revise(on, |member| member.duty = duty))).await.transpose()?;
        Ok((settings, is_replaceable))
    }

    async fn settle(&self, on: &Id<{ Kind::Machine }>, expected: Mode) -> Result<(), DeploymentError> {
        let (settings, is_replaceable) = self.replicating(async |_| self.attend(on, None).await).await?;
        let (machine, project) = (Machine::from(self.runtime(on)?.connection.clone()), &self.deploying.claimed.project);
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
        DeploymentError::all(silent.into_iter().flatten()).map_err(during("restart the writer, which would wait for all of its standbys afterwards"))
    }

    // --- [DEPARTURES]

    async fn expel(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let address = self.instance.address();
        let expelling = self.replicating(async |replicating| {
            let state = self.current().await?;
            let name = self.members(&state, |members| members.name(on.name()))?;
            let quorum = state.replication(self.instance.name()).and_then(|replication| Some(replication.quorum.as_ref()?.without(&name)));
            OptionFuture::from(quorum.map(|quorum| replicating.record_quorum(&address, quorum))).await.transpose()?;
            self.withdraw(on).await
        });
        expelling.await
    }

    async fn release(&self) -> Result<(), DeploymentError> {
        let state = self.current().await?;
        let members = state.services.members(self.instance.name()).filter_map(|server| Some((server.machine?, server.member.slot.as_deref()?)));
        let (staying, leaving): (Vec<_>, Vec<_>) = members.filter(|(on, _)| self.runtime(on).is_ok()).partition(|(on, _)| self.instance.hosting.runs_on(on.name()));
        for (on, slot) in leaving {
            let releasing = self.replicating(async |_| {
                self.end(on).await?;
                let slot = slot.parse::<MemberName>().map_err(|error| DeploymentError::reported(FailureClass::Defect, error))?;
                let released = join_all(staying.iter().map(async |(on, _)| Ok::<_, DeploymentError>(self.target(&state, on)?.postgres()?.release_wal(&slot).await?))).await;
                DeploymentError::collected::<_, ()>(released)?;
                self.withdraw(on).await
            });
            releasing.await?;
        }
        Ok(())
    }

    async fn end(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let (runtime, claimed) = (self.runtime(on)?, &self.deploying.claimed);
        UnitName::Member(self.instance.name().to_string()).dismiss(runtime.connection.clone().into(), &claimed.project).await?;
        Ok(runtime.docker.remove_owned([self.server().as_str()]).await?)
    }

    // --- [RECORDS]

    async fn replicating<T>(&self, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.deploying.claimed.claim.beside([self.instance.address().operation()], work).await
    }

    async fn record(&self, installing: Installing, on: &Id<{ Kind::Machine }>, replicating: Option<&Claim>) -> Result<(), DeploymentError> {
        installing.record(&self.runtime(on)?.docker, self.deploying.claimed.claim, replicating).await
    }

    async fn enroll(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let slot = self.members(&*self.current().await?, |members| members.name(on.name()))?;
        self.revise(on, |member| member.slot = Some(slot.to_string())).await
    }

    async fn withdraw(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> { self.revise(on, |member| (member.slot, member.duty) = (None, None)).await }

    async fn revise(&self, on: &Id<{ Kind::Machine }>, change: impl FnOnce(&mut record::Member)) -> Result<(), DeploymentError> {
        let revising = self.deploying.claimed.claim.update(|next| {
            if let Some(member) = next.services.instances.get_mut(self.instance.name()).and_then(|held| held.members.get_mut(&Location::from(Some(on)))) {
                change(member);
            }
        });
        Ok(revising.await?)
    }

    // --- [READING]

    async fn current(&self) -> Result<Arc<Snapshot>, DeploymentError> { Ok(self.deploying.claimed.claim.current().await?) }

    async fn sample(&self, on: &Id<{ Kind::Machine }>) -> Result<Member, DeploymentError> { Ok(docker::sample::<Member>(&self.runtime(on)?.docker, &self.server()).await?) }

    async fn until(&self, on: &Id<{ Kind::Machine }>, pending: &str, holds: impl Fn(&Member) -> bool) -> Result<(), DeploymentError> {
        loop {
            let reason = match self.sample(on).await {
                Ok(member) if holds(&member) => return Ok(()),
                Ok(_) => pending.to_owned(),
                Err(silent) => format!("does not answer: {silent}"),
            };
            (Instant::now() < self.deadline).ok_or_else(|| DeploymentError::reported(FailureClass::Unavailable, format!("{} {reason}. Apply again once that is over", self.address(on))))?;
            sleep(INTERVAL).await;
        }
    }

    fn members<T>(&self, state: &Snapshot, read: impl FnOnce(Members<'_>) -> T) -> T { read(Members::new(self.instance, &self.deploying.connectivity(state))) }

    fn has_data(&self, state: &Snapshot, on: &Id<{ Kind::Machine }>) -> bool { state.services.has_data(self.instance.name(), on.name()) }

    fn runtime(&self, on: &Id<{ Kind::Machine }>) -> Result<&Runtime, DeploymentError> { self.deploying.host(on.name())?.ready() }

    fn target<'state>(&'state self, state: &'state Snapshot, on: &'state Id<{ Kind::Machine }>) -> Result<ServiceTarget<'state>, DeploymentError> {
        let stored = state.services.member(self.instance.name(), Some(on.name()))?;
        Ok(ServiceTarget { docker: &self.runtime(on)?.docker, stored })
    }

    fn server(&self) -> String { ServiceRole::Server.container_name(&self.deploying.claimed.project, self.instance.name()) }

    fn address(&self, on: &Id<{ Kind::Machine }>) -> Address { self.instance.address().child(Segment::Machine(on.name().clone())) }
}
