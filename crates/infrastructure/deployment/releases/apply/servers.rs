use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use tokio::time::{Instant, sleep};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::containers::published_ports;
use zirbana_firewall::Change;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_placement::{PlanError, scheduling};
use zirbana_postgres::databases::Retirement;
use zirbana_postgres::docker::{self, Container};
use zirbana_postgres::pgbouncer::PoolerLimits;
use zirbana_postgres::replication::{Member, MemberName, Membership, Mode, Policy, Quorum, Role, Standby};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::records::Fingerprint;

use super::Deploying;
use super::hosts::{Host, Runtime};
use crate::application::Platform;
use crate::errors::{both, refused};
use crate::host::ownership::{Component, ServiceRole};
use crate::machines::daemons::UnitName;
use crate::network::ingress::Entrances;
use crate::operator::Claimed;
use crate::services::hosts::{Joined, Operations, ServiceRequest, Services, ShareRequest, Site, settle, unmounted};
use crate::services::members::{Attendance, Attended, Members};
use crate::services::postgres::queues::MessageExchange;
use crate::services::{Administration, Installing, ServiceTarget, poolers, unclaimed};
use crate::state::logins::MemberCredentials;
use crate::state::record::{self, Location, MemberDuty};
use crate::state::volumes::stamp;
use crate::state::work::{self, Infrastructure};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass, during};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct MachineSite<'step, 'run> {
    deploying: &'step Deploying<'run>,
    host: &'step Host<'run>,
}

impl Site for MachineSite<'_, '_> {
    fn includes(&self, owner: &Address) -> bool {
        let is_restored = || owner.kind() == Kind::Container || *owner == scheduling::proxy(&self.host.machine.id);
        self.deploying.includes(owner) && !self.deploying.routes_container(owner) && (!self.deploying.review.is_recovery() || is_restored())
    }

    fn joined<'held>(&'held self, state: &'held Snapshot) -> Option<Joined<'held>> { Some((self.deploying.connectivity(state), &self.host.machine.id)) }

    async fn admit(&self) -> Result<(), DeploymentError> { self.deploying.rule_hosts(Change::Open, [self.host]).await }

    async fn open_poolers(&self, _: &Claimed<'_, Services<'_, Self>>, source: &Instance, server: &Administration<'_>, limits: PoolerLimits) -> Result<(), DeploymentError> {
        let (deploying, name) = (self.deploying, source.name());
        let state = deploying.claimed.claim.with_current_writers().await?;
        let (instance, connectivity) = (deploying.placement.instance(&source.address()).ok_or_else(|| DeploymentError::unplanned(name))?, deploying.connectivity(&state));
        let poolers = poolers::Entrances::new(deploying.claimed, Members::new(instance, &connectivity), server, limits).await?;
        let placed = state.services.stored(name)?.instance.poolers.iter().filter_map(|(location, pooler)| Some((location.machine()?, pooler)));
        let opening = placed.map(async |(on, pooler)| {
            let prepared = deploying.hosts.get(on.name()).and_then(|host| host.runtime.get().zip(host.facts()));
            let Some((Runtime { docker, daemon, installed, .. }, facts)) = prepared else {
                let refreshing = async { poolers.open(on, pooler.port, &poolers::Site::reach(&deploying.claimed, &state, on).await?).await };
                let Some(Err(error)) = OptionFuture::from(pooler.is_ready().then(|| Box::pin(refreshing))).await else { return Ok(()) };
                tracing::warn!(machine = %on, server = %instance.address(), %error, "could not tell its PgBouncer the present logins, so the next copy that starts there does");
                return deploying.claimed.claim.record_pooler(name, Location::from(Some(on)), None).await;
            };
            let site = poolers::Site { connection: facts.connection.clone(), docker: docker.clone(), gateway: daemon.gateway, services: facts.services(), version: installed.clone() };
            poolers.open(on, pooler.port, &site).await
        });
        DeploymentError::settled(opening).await
    }
}

struct Replicating<'step, 'run> {
    deploying: &'step Deploying<'run>,
    instance: &'step Instance<Hosting>,
    deadline: Instant,
}

impl Replicating<'_, '_> {
    const INTERVAL: Duration = Duration::from_secs(1);

    async fn converge(&self, settled: &impl Fn(&Id<{ Kind::Machine }>)) -> Result<(), DeploymentError> {
        let name = self.instance.name();
        self.deploying.claimed.claim.update(|next| _ = next.services.instances.entry(name.clone().into()).or_default().member_logins.get_or_insert_with(MemberCredentials::generate)).await?;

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
        for (service, login) in target.stored.member_logins()?.services() {
            server.issue_service_login(service, login).await?;
        }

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

        self.write(writer).await?;
        for on in following.iter().chain(&joining) {
            self.settle(on, Mode::Following).await?;
        }
        self.enforce(writer).await?;
        self.lower_limits(writer).await?;
        self.release().await?;
        let standing_alone = self.instance.hosting.sole_machine().map(|on| {
            self.replicating(async |replicating| {
                UnitName::Member(name.to_string()).dismiss(self.runtime(on)?.docker.host().machine.clone(), &self.deploying.claimed.project).await?;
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
        let Deploying { claimed, planning, .. } = self.deploying;
        let installing = self.replicating(async |_| self.place(writer, true).await).await?;
        self.settle(writer, Mode::Writing).await?;
        self.record(installing, writer, None).await?;
        let state = self.current().await?;
        let archived = planning.artifacts.archiving.get(self.instance.name()).map(|archiving| Ok::<_, DeploymentError>((self.target(&state, writer)?, archiving))).transpose()?;
        claimed.prepare_archives(archived).await
    }

    async fn enforce(&self, writer: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let address = self.instance.address();
        let enforcing = self.replicating(async |replicating| {
            let state = self.current().await?;
            let policy = self.members(&state, |members| members.policy(writer))?;
            let recorded = state.quorum(self.instance.name());
            let configure = async |_: &str| self.attend(writer, Some(policy.clone())).await.map(drop);
            let record = async |quorum: &Quorum| Ok(replicating.record_quorum(&address, quorum.clone()).await?);
            let server = self.target(&state, writer)?.postgres()?;
            Box::pin(server.enforce_quorum(policy.clone(), recorded, PATIENCE, configure, record)).await.map(drop)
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

    // --- [SERVERS]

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
        let (plan, (installing, failures)) = (plan.split_removals().0, parts.remove(&self.server()).map_or_default(|part| (part.server, part.failures)));
        DeploymentError::all(failures)?;

        let is_replaced = plan.replacement(&self.server()).is_some();
        let machine = &runtime.docker.host().machine;
        let attendance = OptionFuture::from(is_replaced.then(|| Attendance::read(machine, &claimed.project, self.instance.name()))).await.transpose()?.flatten();
        if let Some(attendance) = &attendance {
            let is_writer = self.writer(&state)? == *on;
            let others = self.instance.hosting.machines().filter(|other| is_writer && *other != on && self.has_data(&state, other));
            let silent = join_all(others.map(async |other| self.sample(other).await.err().map(|error| error.at(self.address(other))))).await;
            DeploymentError::all(silent.into_iter().flatten()).map_err(during("restart the writer, which would wait for all of its standbys afterwards"))?;
            attendance.pause(machine.clone()).await?;
        }
        let applied = runtime.docker.apply(plan).await.map(drop).map_err(DeploymentError::from);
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
        let services = self.deploying.host(on.name())?.reported()?.services();
        let is_writer = self.writer(&state)? == *on;
        let installed = OptionFuture::from((is_writer && policy.is_none()).then(|| Attendance::read(&services.machine, project, self.instance.name()))).await.transpose()?.flatten();
        let policy = policy.or_else(|| installed.map(|installed| installed.membership.policy));
        let stanza = self.deploying.artifacts.archiving.get(self.instance.name()).map(|archiving| archiving.stanza.clone());
        let membership = self.members(&state, |members| {
            let policy = policy.map_or_else(|| if is_writer { members.policy_with_data(on) } else { members.policy(on) }, Ok)?;
            let votes = is_writer || members.votes(on, &self.writer(&state)?)?;
            Ok::<_, DeploymentError>(Membership { votes, ..members.membership(on, policy, stanza)? })
        })?;
        let Container { data_directory, .. } = self.target(&state, on)?.postgres()?.container();
        let (votes, data_directory) = (membership.votes, data_directory.to_owned());
        let settings = Attendance { project: project.clone(), instance: self.instance.name().clone(), data_directory, membership }.install(&services, version).await?;
        let duty = Some(MemberDuty { settings, engine: version.clone() });
        self.revise(on, |member| member.duty = duty).await?;
        Ok((settings, votes))
    }

    async fn settle(&self, on: &Id<{ Kind::Machine }>, expected: Mode) -> Result<(), DeploymentError> {
        let (settings, votes) = self.replicating(async |_| self.attend(on, None).await).await?;
        let (machine, project) = (&self.runtime(on)?.docker.host().machine, &self.deploying.claimed.project);
        let (mut failing, mut pending) = (None::<(String, Instant)>, "starts".to_owned());
        while Instant::now() < self.deadline {
            let attended = Attended::read(machine, project, self.instance.name()).await?.filter(|attended| attended.settings == settings);
            let failure = match attended.map(|attended| attended.turn) {
                None => None,
                Some(Err(reason)) => {
                    pending.clone_from(&reason);
                    Some(reason)
                }
                Some(Ok(turn)) if turn.is_settled(expected) => return Ok(()),
                Some(Ok(turn)) if turn.lacks_data() && votes && expected == Mode::Writing =>
                    return Err(refused(&self.address(on), "has lost the data it wrote. One of its standbys has to take its place")),
                Some(Ok(turn)) if turn.lacks_data() && votes => {
                    let expelling = self.replicating(async |replicating| {
                        let (state, address) = (self.current().await?, self.instance.address());
                        let name = self.members(&state, |members| members.name(on.name()))?;
                        let quorum = state.quorum(self.instance.name()).map(|quorum| quorum.without(&name));
                        OptionFuture::from(quorum.map(|quorum| replicating.record_quorum(&address, quorum))).await.transpose()?;
                        self.withdraw(on).await
                    });
                    expelling.await?;
                    return Box::pin(self.settle(on, expected)).await;
                }
                Some(Ok(turn)) => {
                    pending = if turn.lacks_data() { "copies the data of its writer".to_owned() } else { turn.to_string() };
                    None
                }
            };
            failing = failure.map(|reason| failing.filter(|(known, _)| *known == reason).unwrap_or_else(|| (reason, Instant::now())));
            failing.as_ref().is_none_or(|(_, since)| since.elapsed() < PATIENCE).ok_or_else(|| refused(&self.address(on), format!("does not start: {pending}")))?;
            sleep(Self::INTERVAL).await;
        }
        Err(DeploymentError::reported(FailureClass::Unavailable, format!("{} {pending}. Its machine goes on with that by itself. Apply again once it is done", self.address(on))))
    }

    // --- [DEPARTURES]

    async fn release(&self) -> Result<(), DeploymentError> {
        let state = self.current().await?;
        let members = state.services.members(self.instance.name()).filter_map(|server| Some((server.machine?, server.member.slot.as_deref()?)));
        let (staying, leaving): (Vec<_>, Vec<_>) = members.filter(|(on, _)| self.runtime(on).is_ok()).partition(|(on, _)| self.instance.hosting.runs_on(on.name()));
        for (on, slot) in leaving {
            let releasing = self.replicating(async |_| {
                let (runtime, project) = (self.runtime(on)?, &self.deploying.claimed.project);
                UnitName::Member(self.instance.name().to_string()).dismiss(runtime.docker.host().machine.clone(), project).await?;
                runtime.docker.remove_owned([self.server().as_str()]).await?;
                let slot = slot.parse::<MemberName>().map_err(|error| DeploymentError::reported(FailureClass::Defect, error))?;
                let released = join_all(staying.iter().map(async |(on, _)| Ok::<_, DeploymentError>(self.target(&state, on)?.postgres()?.release_wal(&slot).await?))).await;
                DeploymentError::collected::<_, ()>(released)?;
                self.withdraw(on).await
            });
            releasing.await?;
        }
        Ok(())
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
            sleep(Self::INTERVAL).await;
        }
    }

    fn members<T>(&self, state: &Snapshot, read: impl FnOnce(Members<'_>) -> T) -> T { read(Members::new(self.instance, &self.deploying.connectivity(state))) }
    fn has_data(&self, state: &Snapshot, on: &Id<{ Kind::Machine }>) -> bool { state.services.has_data(self.instance.name(), on.name()) }
    fn runtime(&self, on: &Id<{ Kind::Machine }>) -> Result<&Runtime, DeploymentError> { self.deploying.host(on.name())?.ready() }
    fn server(&self) -> String { ServiceRole::Server.container_name(&self.deploying.claimed.project, self.instance.name()) }
    fn address(&self, on: &Id<{ Kind::Machine }>) -> Address { self.instance.address().child(Segment::Machine(on.name().clone())) }

    fn target<'state>(&'state self, state: &'state Snapshot, on: &'state Id<{ Kind::Machine }>) -> Result<ServiceTarget<'state>, DeploymentError> {
        let stored = state.services.member(self.instance.name(), Some(on.name()))?;
        Ok(ServiceTarget { docker: &self.runtime(on)?.docker, stored })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    // --- [SERVICES]

    pub(super) fn requests<'step>(&'step self, host: &'step Host<'run>) -> impl Iterator<Item = ServiceRequest<'step>> {
        host.instances.iter().map(move |source| ServiceRequest::new(source, &self.artifacts.schemas, |owner| self.includes(owner)))
    }

    pub(super) fn services<'step>(&'step self, host: &'step Host<'run>, chosen: impl IntoIterator<Item = ServiceRequest<'step>>) -> Result<Services<'step, MachineSite<'step, 'run>>, DeploymentError> {
        let (on, Runtime { docker, daemon, memory, .. }) = (&host.machine.id, host.ready()?);
        let former = self.state.work_of::<work::servers::Server>(&scheduling::proxy(on).child(Segment::Runtime)).map_or_default(|proxy| proxy.fronts.iter().collect());
        let called = self.placement.fronted(on);
        let recorded = self.state.services.proxy(on).into_iter().flat_map(|proxy| proxy.member.fronts.keys()).filter(|_| called == former);
        let dialed = self.placement.dialed(on).into_iter().cloned().collect();
        let fronted = called.union(&former).copied().chain(recorded).cloned().collect();
        Ok(Services {
            site: MachineSite { deploying: self, host },
            context: &self.claimed,
            docker,
            daemon,
            machine: Some(on),
            requests: chosen.into_iter().collect(),
            containers: &host.containers,
            images: Some(&self.artifacts.images),
            memory: Some(memory),
            archiving: Some(&self.artifacts.archiving),
            fronted,
            dialed,
            kept: &self.kept_units,
            keeps_undeclared: !self.is_complete(),
            ..
        })
    }

    pub(super) async fn serve(&self, name: &Name, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let is_replicated = |server: &Address| self.placement.instance(server).is_some_and(|instance| self.state.is_replicated(instance));
        let services = self.services(host, self.requests(host).filter(|request| !is_replicated(&request.source.address())))?;
        Claimed::new(&services, self.claimed.claim).serve(&host.ready()?.observed, step, &self.placement.dependencies).await?;
        let (turn, on) = (self.fronts.lock().await, &host.machine.id);
        Box::pin(Entrances::new(&self.claimed).install_fronts(on)).await?;
        let (state, fronted) = (self.claimed.state(), self.placement.fronted(on));
        let leading = Box::pin(self.claimed.complete_routes_of(&fronted, &self.connectivity(&state))).await;
        leading.unwrap_or_else(|error| tracing::warn!(machine = %on, %error, "programs there do not reach every process they call yet"));
        drop(turn);
        let blocked = unmounted(step, &self.placement.dependencies);
        let archived = host.instances.iter().filter(|instance| !blocked.contains(&instance.address()) && !is_replicated(&instance.address()) && self.includes(&instance.address()));
        let archived = archived.filter_map(|instance| {
            let stored = state.services.member(instance.name(), Some(name)).ok()?;
            Some((ServiceTarget { docker: &host.runtime.get()?.docker, stored }, self.artifacts.archiving.get(instance.name())?))
        });
        self.claimed.prepare_archives(archived).await
    }

    pub(super) async fn copy_data(&self, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let create = async |owners: &BTreeSet<Address>| {
            let schemas = self.artifacts.schemas.without_files();
            let hosts = self.hosts.values().filter(|host| host.instances.iter().flat_map(|instance| &instance.shares).any(|share| owners.contains(&share.owner)));
            let creating = hosts.map(async |host| {
                let requests = host.instances.iter().map(|source| ServiceRequest::new(source, &schemas, |owner| owners.contains(owner)));
                let exchange = self.exchange(host.instances.iter().map(Instance::name)).await;
                Claimed::new(&self.services(host, requests)?, self.claimed.claim).create(&exchange, owners).await
            });
            DeploymentError::settled(creating).await
        };
        self.claimed.fill_preview(self.review.original, &self.placement.resources.instances, step, create).await
    }

    // --- [DATABASES]

    pub(super) fn apart_from_writer(&self, address: &Address) -> Option<&Id<{ Kind::Machine }>> {
        let (state, instance) = (self.claimed.state(), self.placement.instance(address)?);
        let writer = state.writer_of(instance)?;
        self.review.machine().map(|cut| cut.machine).filter(|machine| *machine != writer)
    }

    pub(super) async fn database(&self, address: &Address, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let state = self.claimed.claim.with_current_writers().await?;
        match state.writer_of(instance) {
            Some(_) if self.review.is_recovery() => return self.lead_programs(instance, |on| self.hosts.get(on.name()).is_some_and(|host| host.runtime.initialized())).await,
            Some(_) => (),
            None => Box::pin(self.admit_hosts(instance, &state)).await?,
        }
        if let Some(returning) = self.apart_from_writer(address) {
            let led = self.lead_programs(instance, |on| on == returning).await;
            led.unwrap_or_else(|error| tracing::warn!(machine = %returning, server = %instance.address(), %error, "could not start its PgBouncer there, so the next copy that starts there does"));
            return Ok(());
        }
        let exchange = self.exchange([instance.name()]).await;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| {
            if result.is_err() || !exchange.moves(owner) {
                settle(step, owner, result);
            }
        };
        let used = self.connectivity(&self.claimed.state()).poolers(instance);
        let ready = used.iter().filter_map(|on| self.hosts.get(on.name())).filter_map(|host| Some((&host.machine.id, host.runtime.get()?, host.facts()?)));
        let placing = ready.map(async |(on, runtime, facts)| self.claimed.place_pooler(instance.name(), on, &facts.connection, &published_ports(&runtime.observed.containers)).await.map(drop));
        DeploymentError::settled::<_, ()>(placing).await?;
        let serving = instance.hosting.machines().filter_map(|on| self.hosts.get(on.name())).filter(|host| !used.is_empty() && host.runtime.initialized());
        self.rule_hosts(Change::Open, serving).await?;
        let leaves_databases = Box::pin(self.contents(instance, &exchange, Some(&settled))).await?;
        self.leaving.lock().extend(leaves_databases.then(|| address.clone()));
        Ok(())
    }

    pub(super) async fn release_server(&self, address: &Address) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let (name, context, state) = (instance.name(), self.claimed.context(), self.claimed.claim.with_current_writers().await?);
        let unclaimed = unclaimed(instance, &state);
        let is_leaving = !unclaimed.is_empty() || self.leaving.lock().contains(&instance.address()) || state.services.is_passing(instance);
        let is_served = state.writer_of(instance).is_some() || state.is_hosted(name);
        if is_leaving && is_served && self.apart_from_writer(address).is_none() {
            let exchange = self.exchange([name]).await;
            Box::pin(self.contents(instance, &exchange, None)).await?;
            Box::pin(context.end_former_logins(instance, &exchange)).await?;
            let revoking = self.claimed.claim.update(|next| {
                if let Some(held) = next.services.instances.get_mut(name) {
                    held.revoke(unclaimed);
                }
            });
            revoking.await?;
        }
        Box::pin(context.discard_moved_databases(name)).await
    }

    async fn admit_hosts(&self, instance: &Instance<Hosting>, state: &Snapshot) -> Result<(), DeploymentError> {
        let (environment, runtime) = (self.claimed.environment, instance.address().child(Segment::Runtime));
        let configuration = &self.inventory.managed.get(instance.name()).ok_or_else(|| PlanError::unrecorded(instance.name()))?.configuration;
        let shut_out = configuration.machines(environment).filter(|machine| state.target(*machine).retains_work() && !state.admits(environment, &runtime, &(&machine.id).into()));
        let admitted = DeploymentError::in_turn(shut_out.map(async |machine| self.claimed.admit_machine(machine, [configuration], state).await)).await;
        DeploymentError::waited(admitted)?.map_or(Ok(()), |reason| Err(refused(&instance.address(), reason)))
    }

    async fn contents(&self, instance: &Instance<Hosting>, exchange: &MessageExchange, settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>) -> Result<bool, DeploymentError> {
        let (state, retirement) = (self.claimed.state(), if settled.is_some() { Retirement::Deferred } else { Retirement::Due });
        let Some(on) = state.writer_of(instance) else {
            let shares = instance.shares.iter().map(|share| ShareRequest::new(share, &self.artifacts.schemas, self.includes(&share.owner)));
            return self.claimed.context().settle_server(instance, &shares.collect::<Vec<_>>(), exchange, retirement, settled, async |_, _| Ok(())).await;
        };
        let host = self.host(on.name())?;
        Claimed::new(&self.services(host, self.requests(host))?, self.claimed.claim).contents(instance.name(), exchange, retirement, settled).await
    }

    pub(super) async fn replicate(&self, address: &Address, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let deadline = Instant::now() + step.remaining()?.saturating_sub(PATIENCE);
        let settled = |on: &Id<{ Kind::Machine }>| step.settle_part(&instance.address().child(Segment::Machine(on.name().clone())), Ok(Outputs::default()));
        Replicating { deploying: self, instance, deadline }.converge(&settled).await
    }

    // --- [POOLERS]

    async fn lead_programs(&self, instance: &Instance<Hosting>, leads: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Result<(), DeploymentError> {
        let used = self.connectivity(&self.claimed.state()).poolers(instance);
        DeploymentError::in_turn(used.iter().filter(|on| leads(on)).map(|on| Box::pin(self.claimed.open_pooler(self, instance, on)))).await
    }

    pub(super) async fn end_poolers(&self) -> Result<(), DeploymentError> {
        let (state, project) = (self.claimed.state(), &self.claimed.project);
        let connectivity = self.connectivity(&state);
        let recorded = state.services.instances.iter().flat_map(|(name, held)| held.poolers.keys().filter_map(Location::machine).map(move |on| (name.0.clone(), on)));
        let observed = self.hosts.values().filter_map(|host| Some((&host.machine.id, host.runtime.get()?))).flat_map(|(on, runtime)| {
            let services = runtime.observed.listed.iter().filter_map(|held| Component::read(held.labels.as_ref()));
            services.filter_map(move |component| if let Component::Service { instance, role: ServiceRole::Pooler } = component { Some((instance, on)) } else { None })
        });
        let is_used = |(name, on): &(Name, &Id<{ Kind::Machine }>)| match self.placement.instance(&state.services.address(name)) {
            Some(instance) => connectivity.poolers(instance).contains(*on),
            None => state.services.instances.contains_key(name) && state.leases_on(name).next().is_some(),
        };
        let ending = recorded.chain(observed).unique().filter(|pooler| !is_used(pooler)).map(async |(name, on)| {
            match self.hosts.get(on.name()).map(|host| host.runtime.get()) {
                Some(Some(runtime)) => {
                    UnitName::Router(name.to_string()).dismiss(runtime.docker.host().machine.clone(), project).await?;
                    runtime.recovery.remove_owned([ServiceRole::Pooler.container_name(project, &name).as_str()]).await?;
                }
                Some(None) => return Ok(()),
                None => {}
            }
            Ok(self.claimed.claim.update(|next| next.services.instances.get_mut(&name).into_iter().for_each(|held| drop(held.poolers.remove(&Location::from(Some(on)))))).await?)
        });
        DeploymentError::settled(ending).await
    }
}
