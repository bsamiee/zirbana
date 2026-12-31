use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::DeviceRequest;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::process::Ready;
use zirbana::container::{Container, Lifetime};
use zirbana::daemon::HostDuty;
use zirbana::machine::{Machine, assets::Disk};
use zirbana::names::{Key, Name};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::volume::Volume;
use zirbana_docker::projects::{Observation, plan::at_once, replacement::Handover};
use zirbana_docker::registries::Configuration;
use zirbana_docker::{Docker, ProjectClient};
use zirbana_firewall::{Change, Policy};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_placement::{PlanError, scheduling};
use zirbana_postgres::databases::Retirement;
use zirbana_postgres::pgbouncer::PoolerLimits;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_reachability::paths::Path;
use zirbana_service_manager::supervision::Scope;

use super::Deploying;
use crate::DeploymentError;
use crate::application::Platform;
use crate::application::configuration::{Connected, Surroundings};
use crate::containers;
use crate::errors::{both, refused};
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{install, while_locked};
use crate::machines::daemons::{Programs, ProjectServices, manager, trust};
use crate::machines::hosts::{Engine, Facts, Provision, Reached, gpu_requests};
use crate::machines::{prepare_docker, servers};
use crate::network::connectivity::Probe;
use crate::network::ingress::Entrances;
use crate::observation::collection;
use crate::observation::duties::HostDuties;
use crate::observation::monitoring::roles::Roles;
use crate::operator::Claimed;
use crate::plan::Deployment;
use crate::plan::graph::{Planning, Readiness};
use crate::services::hosts::{Joined, ServiceRequest, Services, ShareRequest, Site};
use crate::services::operations::{settle, unmounted};
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::RelayHost;
use crate::services::{Administration, Reconciled, ServiceTarget, unclaimed};
use crate::state::release::Replica;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{self, Infrastructure};
use crate::state::{Identities, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Host<'run> {
    pub machine: &'run Machine,
    pub instances: Vec<Instance>,
    pub runtime: OnceCell<Runtime>,
    containers: Vec<Container>,
    pub planned: Option<&'run Reached>,
    known: Option<&'run Facts>,
    observed: OnceCell<Facts>,
}

pub(super) struct Runtime {
    pub connection: zirbana_ssh::Client,
    pub docker: ProjectClient,
    pub recovery: ProjectClient,
    pub daemon: zirbana_docker::Daemon,
    pub devices: BTreeMap<String, DeviceRequest>,
    pub observed: Arc<Observation>,
    memory: BTreeMap<Address, Size>,
    pub installed: Option<String>,
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, deployment: &'run Deployment<'run>, planning: &Planning<'run>) -> Self {
        let (name, resources, inventory) = (machine.id.name(), &deployment.assignment.placement.resources, planning.inventory);
        let instances = resources.instances.iter().filter(|instance| deployment.refusals.of(&instance.address()).is_none()).filter_map(|instance| instance.on(name));
        let containers = resources.containers.iter().filter(|container| container.on == machine.id && planning.readiness(&(&container.id).into()) == Readiness::Ready);
        let is_reconnecting = planning.way(name).filter_map(|step| inventory.machines.get(step)?.provision).any(Provision::is_reconnecting);
        Self {
            machine,
            instances: instances.collect(),
            runtime: OnceCell::new(),
            containers: containers.map(|container| Container { on: (), ..container.clone() }).collect(),
            planned: deployment.assignment.connections.get(name).filter(|_| !is_reconnecting),
            known: inventory.host(name),
            observed: OnceCell::new(),
        }
    }

    pub(super) fn facts(&self) -> Option<&Facts> { self.observed.get().or(self.known) }

    pub(super) fn reported(&self) -> Result<(&zirbana_ssh::Client, &Facts), DeploymentError> { Ok((&self.ready()?.connection, self.facts().ok_or_else(|| self.unprepared())?)) }

    pub(super) fn ready(&self) -> Result<&Runtime, DeploymentError> { self.runtime.get().ok_or_else(|| self.unprepared()) }

    fn unprepared(&self) -> DeploymentError { servers::unsupported(self.machine, "the host is not prepared") }
}

// --- [SITES]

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
        self.deploying.open_poolers(source.name(), server, limits).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    pub(super) fn host(&self, name: &Name) -> Result<&'run Host<'run>, DeploymentError> { self.hosts.get(name).ok_or_else(|| DeploymentError::unplanned(name)) }

    pub(super) async fn supplied<'request, T>(
        &self,
        on: &Id<{ Kind::Machine }>,
        probe: &Probe<'_>,
        owner: &Address,
        requests: impl IntoIterator<Item = (&'request App, &'request Key)>,
        trust: Option<String>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let state = self.claimed.state();
        let connectivity = self.connectivity(&state);
        let surroundings = Surroundings { values: self.claimed.values(), connectivity: &connectivity, grants: &self.grants, addresses: self.addresses() };
        let (supplied, given) = surroundings.connect(&on.clone().into(), probe, owner, requests, trust, read).await?;
        self.record_paths(owner, &on.into(), &given).await?;
        Ok(supplied)
    }

    pub(super) async fn record_paths(&self, caller: &Address, on: &Address, given: &BTreeMap<Address, Path<Address>>) -> Result<(), DeploymentError> {
        if given.is_empty() && !self.claimed.state().paths.contains_key(caller) {
            return Ok(());
        }
        Ok(self.claimed.claim.update(|next| next.paths.entry(caller.clone()).or_default().add(on, given)).await?)
    }

    // --- [FIREWALL]

    pub(super) async fn rule_hosts<'host>(&self, change: Change, hosts: impl IntoIterator<Item = &'host Host<'run>>) -> Result<(), DeploymentError>
    where 'run: 'host {
        let state = self.claimed.state();
        let connectivity = &self.connectivity(&state);
        let ruling = hosts.into_iter().map(async |host| {
            let (client, facts) = host.reported()?;
            self.claimed.rule_host(host.machine, &client.clone().into(), change, &connectivity.host_policy(host.machine, facts)).await
        });
        DeploymentError::settled(ruling).await
    }

    pub(super) fn unsettled_ports(&self, state: &Snapshot, process: &Address) -> Vec<(Id<{ Kind::Machine }>, Policy)> {
        let address = process.operation();
        let is_ready = |machine: &Name| self.hosts.get(machine).is_some_and(|host| host.runtime.initialized());
        let holds = |machine: &Name, policy: &Policy| state.holds(&address, machine, Change::Set, policy) && !self.changed_rules(machine, policy).contains(&address);
        let policies = self.connectivity(state).copy_policies(process).into_iter();
        policies.filter(|(machine, policy)| is_ready(machine.name()) && !holds(machine.name(), policy)).collect()
    }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, claimed, project) = (self.host(name)?, &self.claimed, &self.claimed.project);
        let id = &host.machine.id;
        let within = operation_timeout(&step.change.address);
        let connection = Box::pin(claimed.first_login(host.machine, Identities::of(&claimed.state(), step))).await?;
        claimed.enroll(host.machine, self.state, &connection).await?;
        claimed.release_departed(&claimed.state(), id, &connection.clone().into(), within).await?;
        let workloads = gpu_requests(project, self.placement.runs_on(id));
        let is_dialed = |planned: &&Reached| planned.connection.config().host == connection.config().host;
        let current = host.planned.filter(is_dialed).filter(|_| workloads.is_empty()).and_then(|planned| planned.current(claimed.claim.lease()));
        let (connection, Engine { docker, daemon, observed }) = match current {
            Some(engine) => (connection, engine.clone()),
            None => {
                let connection = prepare_docker(connection, within / 2).await?;
                let (facts, Reached { connection, engine, .. }) = Box::pin(claimed.observe_host(connection, Some(&workloads))).await?;
                drop(host.observed.set(facts));
                (connection, engine.ok_or_else(|| servers::unsupported(host.machine, "Docker stopped answering during preparation"))?)
            }
        };
        let facts = host.facts().ok_or_else(|| host.unprepared())?;
        let engine = daemon.info.id.as_deref().filter(|value| !value.is_empty());
        let planned = step.request.work_of::<work::machines::Runtime>();
        if planned.and_then(|planned| planned.engine.id()).is_some_and(|planned| Some(planned) != engine) {
            return Err(servers::unsupported(host.machine, "the Docker engine changed after planning"));
        }
        let memory = self.admit(id)?;
        let machine = zirbana_machine::Machine::from(connection.clone());
        if facts.lacks_registries() {
            let registry = claimed.registry()?;
            while_locked(&machine, EngineHome::System, async { Ok(Configuration::System.allow(&machine, &registry.connections).await?) }).await?;
        }
        if step.change.recorded {
            step.admit().await?;
            if planned.is_some_and(|planned| planned.upkeep.is_some()) {
                claimed.place_upkeep(&connection, &host.machine.upkeep, within).await?;
            }
            let state = claimed.state();
            let (address, policy) = (&step.change.address, self.connectivity(&state).host_policy(host.machine, facts));
            if self.changed_rules(name, &policy).contains(address) {
                claimed.install(address, host.machine, &machine, Change::Open, &policy).await?;
            }
            claimed.rule_host(host.machine, &machine, Change::Open, &policy).await?;
        }
        if claimed.environment.is_observed() {
            collection::persistent_journal(&machine).await?;
        }
        let outputs = Outputs::of::<work::machines::Runtime>(engine.map(str::to_owned));
        let recovery = claimed.claim.fenced(Docker::connect(docker.host().clone())?.with_request_timeout(Ready::within().into()).project(project, docker.concurrency));
        let docker = claimed.claim.fenced(docker);
        let accelerators = facts.accelerators();
        let devices = accelerators.map(|held| held.inventory.claim(&workloads)).transpose().map_err(|error| DeploymentError::from(error).at(id))?.unwrap_or_default();
        let state = claimed.state();
        let connectivity = self.connectivity(&state);
        let is_member = |instance: &Instance<Hosting>| self.state.is_replicated(instance) && (instance.hosting.runs_on(name) || connectivity.poolers(instance).contains(id));
        let is_supervised = self.duties(host, &state).is_needed()
            || self.placement.resources.instances.iter().any(is_member)
            || self.placement.runs_on(id).any(|(run, _)| run.trigger.is_deferred() && self.includes(&(&run.process.app).into()))
            || host.containers.iter().any(|unit| unit.run.is_task() || matches!(unit.lifetime, Lifetime::Expiring { .. }));
        let daemons = self.placement.resources.daemons.iter().filter(|unit| unit.on == *id && self.readiness(&(&unit.id).into()) == Readiness::Ready);
        let probed = daemons.filter(|unit| matches!(unit.keep.ready, Some(zirbana::daemon::Readiness::Probe(_)))).map(|unit| unit.scope);
        let scopes = probed.chain(is_supervised.then_some(Scope::System)).collect::<BTreeSet<_>>();
        let installing = OptionFuture::from((!scopes.is_empty()).then(async || {
            let release = claimed.host.engine.release(name, &facts.machine.platform.architecture).await?;
            step.admit().await?;
            install(&manager(machine, &facts.home), &release, &scopes).await?;
            Ok::<_, DeploymentError>(release.version)
        }));
        let settling = async {
            let (is_replacing, bridge) = (!observed.replacing().is_empty(), project.network());
            if is_replacing {
                docker.recover(|unit| self.owns(name, unit)).await?;
            }
            let is_joined = observed.networks.iter().any(|held| held.name.as_ref() == Some(&bridge.name)) || self.placement.runs_on(id).next().is_none();
            if !is_joined {
                docker.ensure_network(bridge).await?;
            }
            Ok::<_, DeploymentError>(if is_replacing || !is_joined { Arc::new(docker.observe().await?) } else { observed })
        };
        let (joined, installed) = tokio::join!(Box::pin(settling), Box::pin(installing));
        let (observed, installed) = both(joined, installed.transpose())?;
        let placed = state.placed_replicas(&self.placement);
        let is_left = |replica: &Replica| {
            let is_unplaced = self.placement.refused.is_empty() && !placed.contains(replica);
            is_unplaced && replica.machine() == Some(name) && claimed.claim.writes(&replica.owner) && state.services.server(&replica.owner).is_none()
        };
        claimed.claim.update(|next| next.forget_gone(&observed, is_left)).await?;
        drop(host.runtime.set(Runtime { connection, docker, recovery, daemon, devices, observed, memory, installed }));
        Ok(outputs)
    }

    fn admit(&self, id: &Id<{ Kind::Machine }>) -> Result<BTreeMap<Address, Size>, DeploymentError> {
        let (evidence, _) = self.claimed.observed(Some(self.state), |known| {
            let host = self.hosts.get(known).filter(|host| known == id.name() || host.runtime.initialized() || self.is_known(known))?;
            Some((host.facts()?, host.runtime.get().map(|runtime| &*runtime.observed)))
        });
        let state = self.claimed.state();
        let connectivity = self.connectivity(&state);
        let evidence = Evidence { hosts: connectivity.hosts.hosts().cloned().collect(), ..evidence };
        let mut admission = self.placement.admit(Some(id), &evidence);
        admission.result.map_err(PlanError::Conflicts)?;
        Ok(admission.memory.remove(id).unwrap_or_default())
    }

    // --- [FILESYSTEMS]

    pub(super) async fn mount_disk(&self, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (state, address) = (&self.claimed.state(), Address::from(Segment::Disk(name.clone())));
        let disk = self.claimed.require::<Disk>(name)?;
        let machine = self.host(disk.on.name())?.ready()?.connection.clone().into();
        let asset = self.claimed.asset(&address, Identities::of(state, step)).await?;
        let guest = step.bounded(asset.guest_disk()).await??;
        guest.prepare(&self.claimed, &machine, state, step).await
    }

    // --- [VOLUMES]

    pub(super) async fn volume(&self, name: &Name, request: uuid::Uuid) -> Result<(), DeploymentError> {
        let volume = self.placement.resources.volumes.iter().find(|volume| volume.id.name() == name).ok_or_else(|| DeploymentError::unplanned(name))?;
        let state = self.claimed.state();
        let volume = &*containers::volumes::in_place(&state.volumes, volume);
        if let Some(filesystem) = volume.shared_filesystem() {
            return self.open_volume(volume, filesystem, request).await;
        }
        let machines = volume.on.machines().filter(|on| self.prepares(&Address::from(*on))).collect::<Vec<_>>();
        let clusters = volume.on.clusters().collect::<Vec<_>>();
        (!machines.is_empty() || !clusters.is_empty()).ok_or_else(|| refused(&Address::from(&volume.id), "has no machine and no cluster to stand on"))?;
        let claiming = clusters.into_iter().map(|cluster| self.claimed.provide_claim(cluster, volume));
        let preparing = machines.into_iter().map(|on| self.provide_volume(volume, on, request));
        let (prepared, claimed) = tokio::join!(join_all(preparing), join_all(claiming));
        DeploymentError::collected(prepared.into_iter().chain(claimed))
    }

    pub(super) async fn provide_volume(&self, volume: &Volume<Assignment>, on: &Id<{ Kind::Machine }>, request: uuid::Uuid) -> Result<(), DeploymentError> {
        let Runtime { connection, docker, observed, .. } = self.host(on.name())?.ready()?;
        let machine = zirbana_machine::Machine::from(connection.clone());
        containers::volumes::Declaration { docker, observed, volume, request, on: Some(on), machine: &machine, home: EngineHome::System }.provide(self.claimed.claim).await
    }

    // --- [SERVICES]

    pub(super) fn requests<'step>(&'step self, host: &'step Host<'run>) -> impl Iterator<Item = ServiceRequest<'step>> {
        host.instances.iter().map(move |source| ServiceRequest::new(source, &self.deployment.artifacts.schemas, |owner| self.includes(owner)))
    }

    pub(super) fn services<'step>(
        &'step self,
        host: &'step Host<'run>,
        requests: impl IntoIterator<Item = ServiceRequest<'step>>,
    ) -> Result<Services<'step, MachineSite<'step, 'run>>, DeploymentError> {
        let (on, Runtime { docker, daemon, memory, .. }) = (&host.machine.id, host.ready()?);
        let former = self.state.work_of::<work::servers::Server>(&scheduling::proxy(on).child(Segment::Runtime)).map_or_default(|proxy| proxy.fronts.iter().collect());
        let called = self.placement.fronted(on);
        let recorded = self.state.services.proxy(on).into_iter().flat_map(|proxy| proxy.member.fronts.keys()).filter(|_| called == former);
        let fronted = called.union(&former).copied().chain(recorded).cloned().collect();
        Ok(Services {
            site: MachineSite { deploying: self, host },
            context: &self.claimed,
            docker,
            daemon,
            machine: Some(on),
            requests: requests.into_iter().collect(),
            containers: &host.containers,
            images: Some(&self.deployment.artifacts.images),
            memory: Some(memory),
            archiving: Some(&self.deployment.artifacts.archiving),
            fronted,
            kept: self.kept_units(),
            keeps_undeclared: !self.is_complete(),
            ..
        })
    }

    pub(super) async fn serve(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let is_replicated = |server: &Address| self.placement.instance(server).is_some_and(|instance| self.state.is_replicated(instance));
        let services = self.services(host, self.requests(host).filter(|request| !is_replicated(&request.source.address())))?;
        Claimed::new(&services, self.claimed.claim).serve(&host.ready()?.observed, step, &self.placement.dependencies).await?;
        self.lead_callers(&host.machine.id).await?;
        let (state, blocked) = (self.claimed.state(), unmounted(step, &self.placement.dependencies));
        let archived = host.instances.iter().filter(|instance| !blocked.contains(&instance.address()) && !is_replicated(&instance.address()) && self.includes(&instance.address()));
        let archived = archived.filter_map(|instance| {
            let stored = state.services.member(instance.name(), Some(name)).ok()?;
            Some((ServiceTarget { docker: &host.runtime.get()?.docker, stored }, self.deployment.artifacts.archiving.get(instance.name())?))
        });
        self.claimed.prepare_archives(archived).await
    }

    async fn lead_callers(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let _turn = self.fronts.lock().await;
        Box::pin(Entrances::new(&self.claimed).install_fronts(on)).await?;
        let (state, fronted) = (self.claimed.state(), self.placement.fronted(on));
        let leading = Box::pin(self.claimed.complete_routes_of(&fronted, &self.connectivity(&state))).await;
        leading.unwrap_or_else(|error| tracing::warn!(machine = %on, %error, "programs there do not reach every process they call yet"));
        Ok(())
    }

    pub(super) async fn copy_data(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let create = async |owners: &BTreeSet<Address>| {
            let schemas = self.deployment.artifacts.schemas.without_files();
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

    async fn contents(&self, instance: &Instance<Hosting>, exchange: &MessageExchange, settled: Option<&dyn Fn(&Address, Result<(), DeploymentError>)>) -> Result<Reconciled, DeploymentError> {
        let (state, retirement) = (self.claimed.state(), if settled.is_some() { Retirement::Deferred } else { Retirement::Due });
        let Some(on) = state.writer_of(instance) else {
            let shares = instance.shares.iter().map(|share| ShareRequest::new(share, &self.deployment.artifacts.schemas, self.includes(&share.owner)));
            return self.claimed.context().settle_server(instance, &shares.collect::<Vec<_>>(), exchange, retirement, settled, async |_, _| Ok(())).await;
        };
        let host = self.host(on.name())?;
        Claimed::new(&self.services(host, self.requests(host))?, self.claimed.claim).contents(instance.name(), exchange, retirement, settled).await
    }

    // --- [DATABASES]

    pub(super) fn apart_from_writer(&self, address: &Address) -> Option<&Id<{ Kind::Machine }>> {
        let (state, instance) = (self.claimed.state(), self.placement.instance(address)?);
        let writer = state.writer_of(instance)?;
        self.review.machine().map(|cut| cut.machine).filter(|machine| *machine != writer)
    }

    async fn admit_hosts(&self, instance: &Instance<Hosting>, state: &Snapshot) -> Result<(), DeploymentError> {
        let (environment, runtime) = (self.claimed.environment, instance.address().child(Segment::Runtime));
        let configuration = &self.inventory.managed.get(instance.name()).ok_or_else(|| PlanError::unrecorded(instance.name()))?.configuration;
        let shut_out = configuration.machines(environment).filter(|machine| state.target(*machine).retains_work() && !state.admits(environment, &runtime, &(&machine.id).into()));
        let admitting = stream::iter(shut_out).then(async |machine| self.claimed.admit_machine(machine, [configuration], state).await);
        let waiting = DeploymentError::waited(DeploymentError::collected(admitting.collect::<Vec<_>>().await))?;
        waiting.map_or(Ok(()), |reason| Err(refused(&instance.address(), reason)))
    }

    pub(super) async fn database(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let state = self.claimed.claim.with_current_writers().await?;
        match state.writer_of(instance) {
            Some(_) if self.review.is_recovery() => return self.lead_programs(instance).await,
            Some(_) => (),
            None => Box::pin(self.admit_hosts(instance, &state)).await?,
        }
        if let Some(returning) = self.apart_from_writer(address) {
            self.lead_from(instance, returning).await;
            return Ok(());
        }
        let exchange = self.exchange([instance.name()]).await;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| {
            if result.is_err() || !exchange.moves(owner) {
                settle(step, owner, result);
            }
        };
        self.place_poolers(instance).await?;
        let Reconciled { leaves_databases, .. } = Box::pin(self.contents(instance, &exchange, Some(&settled))).await?;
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

    // --- [SUPERVISION]

    fn duties<'held>(&'held self, host: &'held Host<'run>, state: &'held Snapshot) -> HostDuties<'held> {
        let (machine, roles) = (&host.machine.id, Roles::new(self.claimed.environment, &self.entrances));
        let hosted = self.serves(&self.placement, machine.name()).then_some(host.instances.as_slice());
        HostDuties { operator: &self.claimed, placement: &self.placement, state, machine, roles, hosted }
    }

    pub(super) async fn supervise(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (id, runtime, state, complete) = (&host.machine.id, host.ready()?, self.claimed.state(), self.is_complete());
        let (connection, facts) = host.reported()?;
        let units = ProjectServices::new(&self.claimed, manager(connection.clone().into(), &facts.home), Some(id));

        // --- [DECLARED]

        let exchange = self.exchange(host.instances.iter().map(Instance::name)).await;
        let assigned = self.duties(host, &state);
        let connectivity = self.connectivity(&state);
        let relaying = assigned.hosted.map(async |_| {
            let relays = RelayHost { exchange: &exchange, connectivity: &connectivity, machine: id };
            let (relay, given) = relays.relay(Some(&units.manager.machine)).await?;
            self.record_paths(&relays.caller(), &id.into(), &given).await?;
            Ok(relay)
        });
        let relay = OptionFuture::from(relaying).await.unwrap_or(Ok(None));
        let selects = |owner: &Address| self.readiness(owner) == Readiness::Ready;
        let programs = units.programs(&self.placement.resources.daemons, selects);
        let (mut duties, programs) = tokio::join!(Box::pin(assigned.read(relay, &facts.machine.platform.architecture)), programs);
        let (Programs { daemons: here, services: declared, failures }, unlocated) = programs.map_or_else(|error| (Programs::default(), Some(error)), |programs| (programs, None));
        failures.iter().filter(|(owner, _)| selects(owner)).for_each(|(owner, error)| step.settle_part(owner, Err(error.clone())));
        step.admit().await?;

        // --- [OBSERVERS]

        let beside = declared.into_iter().chain(duties.values().filter_map(|service| service.as_ref().ok()?.clone())).collect::<Vec<_>>();
        let observer = runtime.installed.as_ref().map(|version| assigned.assigned_monitor(&units.manager, version, &beside, complete));
        let observer = OptionFuture::from(observer).await.transpose().map(Option::flatten);
        let services = beside.into_iter().chain(observer.as_ref().ok().into_iter().flatten().cloned()).collect::<Vec<_>>();
        duties.insert(HostDuty::Monitor, observer);

        // --- [CHANGES]

        let is_included = |daemon: &Id<{ Kind::Daemon }>| match HostDuty::try_from(daemon.name()).ok().and_then(|duty| duties.get(&duty)) {
            Some(Ok(service)) => service.is_some() || complete,
            Some(Err(_)) => false,
            None => {
                let (address, located) = (Address::from(daemon), here.iter().find(|located| located.id == *daemon));
                let is_open = unlocated.is_none() && !failures.contains_key(&address) && selects(&address) && !self.keeps(&address);
                is_open && located.map_or(complete, |daemon| !self.claimed.values().is_bound(daemon))
            }
        };
        let observed = self.inventory.units.get(name).filter(|_| host.planned.is_some_and(|planned| planned.current(self.claimed.claim.lease()).is_some()));
        let supervised = units.reconcile(&services, &is_included, observed).await;
        if supervised.is_ok() {
            let included = services.iter().filter_map(|service| units.daemon_id(&service.id.name).and_then(|id| is_included(&id).then_some((id, service))));
            included.for_each(|(id, service)| match here.iter().find(|daemon| daemon.id == id) {
                Some(daemon) => {
                    let address = Address::from(&id);
                    step.settle_part(&address, units.daemon(service, daemon, state.secrets::<work::machines::Daemon>(&address)));
                }
                None => step.settle_part(&StepKind::Duty(name, id.name()).into(), units.duty(service)),
            });
        }
        let unread = duties.into_values().filter_map(Result::err);
        DeploymentError::all(unlocated.into_iter().chain(supervised.err()).chain(unread))
    }

    pub(super) async fn bound_daemon(&self, owner: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let daemon = self.placement.daemon(owner).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let (connection, Facts { home, .. }) = self.host(daemon.on.name())?.reported()?;
        let machine = zirbana_machine::Machine::from(connection.clone());
        let units = ProjectServices::new(&self.claimed, manager(machine.clone(), home), Some(&daemon.on));
        let Programs { services, failures, .. } = units.programs(&self.placement.resources.daemons, |address| address == owner).await?;
        DeploymentError::all(failures.into_values())?;
        let (trust, values) = (trust(EngineHome::new(daemon.scope, home), &self.claimed.project), self.claimed.values());
        let program = values.daemon(daemon);
        let supplied = self.supplied(&daemon.on, &Probe::Host(&machine), owner, program.connections(), Some(trust), |connected| program.resolve(connected)).await?;
        step.admit().await?;
        units.bind(services, daemon, supplied, self.claimed.state().secrets::<work::machines::Daemon>(owner)).await
    }

    // --- [CONTAINERS]

    pub(super) async fn bound_container(&self, owner: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let container = self.placement.container(owner).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let host = self.host(container.on.name())?;
        let declared = host.containers.iter().find(|declared| declared.id == container.id).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let (docker, program) = (&host.ready()?.docker, self.claimed.values().container(declared));
        let inputs = self.supplied(&host.machine.id, &Probe::Container(docker), owner, program.connections(), None, |connected| program.resolve(connected)).await?;
        let withdraw = async |leaving: &[zirbana_docker::containers::Container]| self.withdraw_container(owner, docker, leaving).await;
        Claimed::new(&self.services(host, Vec::new())?, self.claimed.claim).container(declared, inputs, step, withdraw).await
    }

    pub(super) async fn finish_containers(&self, name: &Name) -> Result<(), DeploymentError> {
        let (host, project) = (self.host(name)?, &self.claimed.project);
        let docker = &host.ready()?.docker;
        let settling = host.containers.iter().map(async |container| Ok(docker.settle(&project.container_name(container.id.name()), Handover::Complete).await?));
        DeploymentError::settled::<(), ()>(settling).await?;
        if self.unclaimed(name).is_empty() {
            return Ok(());
        }
        let state = self.claimed.state();
        let kept = self.units_beside(&self.read_exchange().await.awaited()).into_iter().chain(state.pooler_units(project)).collect();
        let services = Services { kept: &kept, ..self.services(host, self.requests(host))? };
        let operations = services.operations(self.claimed.claim.into(), &docker.observe().await?, &BTreeSet::new(), |_| false).await?;
        docker.apply(operations.plan.removals(), at_once).await.into_result()?;
        Ok(())
    }

    pub(super) async fn discard(&self, name: &Name) -> Result<(), DeploymentError> {
        let current = self.apps.values().filter_map(|app| app.image(name)).cloned();
        let jobs = Box::pin(self.claimed.open_jobs(&self.claimed.state(), self.claimed.claim.into())).await;
        let on = (name, &self.host(name)?.ready()?.docker);
        self.claimed.state().discard_unused(on, &jobs, |app| self.includes(app), |app| self.current(app), current, self.is_whole()).await
    }
}
