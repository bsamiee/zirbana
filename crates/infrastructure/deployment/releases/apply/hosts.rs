use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::nonpoison::Mutex;

use bollard::models::DeviceRequest;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::container::{Container, Lifetime, Run};
use zirbana::daemon::HostDuty;
use zirbana::machine::{Machine, assets::Disk};
use zirbana::names::{Key, Name};
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::volume::Volume;
use zirbana_docker::projects::{Observation, plan::Desired, plan::at_once, replacement::Handover};
use zirbana_docker::{Docker, ProjectClient};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_placement::{PlacementConflict, PlanError, scheduling};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_reachability::paths::Path;
use zirbana_service_manager::supervision::Scope;
use zirbana_state::StateFailure;

use super::Deploying;
use crate::DeploymentError;
use crate::application::Platform;
use crate::application::configuration::{Connected, Surroundings};
use crate::application::container::launching;
use crate::containers;
use crate::errors::{both, refused};
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{Destination, install};
use crate::machines::configuration::Rules;
use crate::machines::daemons::{Programs, ProjectServices, manager, trust};
use crate::machines::hosts::{Engine, Facts, GpuWorkloads, Provision, Reached};
use crate::machines::{allow_registries, prepare_docker, servers};
use crate::network::connectivity::{Connectivity, Probe};
use crate::network::ingress::Entrances;
use crate::observation::collection;
use crate::observation::duties::HostDuties;
use crate::operator::Claimed;
use crate::plan::Deployment;
use crate::plan::graph::{Planning, Readiness};
use crate::plan::inventory::demand;
use crate::services::credentials::Change;
use crate::services::hosted::unclaimed;
use crate::services::hosts::{ServiceRequest, Services, Site};
use crate::services::operations::{settle, unmounted};
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::RelayHost;
use crate::services::{Administration, Reconciled, ServiceTarget};
use crate::state::availability::Vacancy;
use crate::state::release::Replica;
use crate::state::replicas::Replicas;
use crate::state::retention::OpenJobs;
use crate::state::work::machines::HostRuntime;
use crate::state::work::rotation::Direction;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::{self, Infrastructure};
use crate::state::{Identities, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Host<'run> {
    pub machine: &'run Machine,
    pub instances: Vec<Instance>,
    pub runtime: OnceCell<Runtime>,
    containers: Vec<Container<Lifecycle<NonZero<u16>>>>,
    pub planned: Option<&'run Reached>,
    known: Option<&'run Facts>,
    observed: OnceCell<Facts>,
    login: OnceCell<zirbana_ssh::Client>,
}

pub(super) struct Runtime {
    pub connection: zirbana_ssh::Client,
    pub docker: ProjectClient,
    pub recovery: ProjectClient,
    pub daemon: zirbana_docker::Daemon,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub observed: Observation,
    pub desired: Desired,
    memory: BTreeMap<Address, Size>,
    pub installed: Option<(Destination, String)>,
}

impl Runtime {
    pub(super) async fn remove(&self, unit: &str) -> Result<(), DeploymentError> {
        self.docker.stop(unit).await?;
        let held = self.docker.container(unit).await?;
        Ok(self.docker.remove_owned(held.iter().map(|held| held.id.as_str())).await?)
    }
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, deployment: &'run Deployment<'run>, planning: &Planning<'run>) -> Self {
        let (name, resources, observed) = (machine.id.name(), &deployment.assignment.placement.resources, &planning.inventory.machines);
        let instances = resources.instances.iter().filter(|instance| deployment.refusals.of(&instance.address()).is_none()).filter_map(|instance| instance.on(name));
        let containers = resources.containers.iter().filter(|container| container.on == machine.id && planning.readiness(&(&container.id).into()) == Readiness::Ready);
        let is_reconnecting = planning.way(name).filter_map(|step| observed.get(step)?.provision).any(Provision::is_reconnecting);
        Self {
            machine,
            instances: instances.collect(),
            runtime: OnceCell::new(),
            containers: containers.map(|container| Container { on: (), ..container.clone() }).collect(),
            planned: deployment.assignment.machines.get(name).filter(|_| !is_reconnecting),
            known: observed.get(name).and_then(|known| known.host.as_ref()),
            observed: OnceCell::new(),
            login: OnceCell::new(),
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

    fn connectivity<'held>(&'held self, state: &'held Snapshot) -> Option<Connectivity<'held>> { Some(self.deploying.connectivity(state)) }

    async fn admit(&self) -> Result<(), DeploymentError> {
        let state = self.deploying.claimed.state();
        let connectivity = self.deploying.connectivity(&state);
        self.deploying.admit_connections(&connectivity).await?;
        self.deploying.claimed.rule_host(&connectivity, self.host.machine, self.host.reported()?, zirbana_firewall::Change::Open).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planning<'_> {
    pub(crate) fn needed_units(&self, machine: &Name) -> BTreeSet<String> {
        let on = |held: &Id<{ Kind::Machine }>| held.name() == machine;
        let instances = self.placement.resources.instances.iter().filter(|instance| instance.hosting.runs_on(machine)).map(|instance| instance.address().child(Segment::Runtime));
        let containers = self.placement.resources.containers.iter().filter(|container| on(&container.on)).map(|container| Address::from(&container.id));
        instances.chain(containers).flat_map(|address| self.placed(&address)).map(|(_, unit)| unit).chain(self.kept_units().iter().cloned()).collect()
    }
}

impl<'run> Deploying<'run> {
    pub(super) fn host(&self, name: &Name) -> Result<&'run Host<'run>, DeploymentError> { self.hosts.get(name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() }) }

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
        let giving = self.claimed.claim.update(|next| {
            next.paths.entry(caller.clone()).or_default().add(on, given);
            Ok::<_, DeploymentError>(())
        });
        giving.await
    }

    // --- [CONNECTIONS]

    pub(super) async fn login(&self, host: &Host<'_>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<zirbana_ssh::Client, DeploymentError> {
        let (state, server) = (self.claimed.state(), Address::from(&host.machine.id));
        let is_moved = self.way(host.machine.id.name()).any(|hop| self.machines.get(hop).is_some_and(|reached| state.is_former_address(hop, &reached.connection.config().host)));
        let sign_in = || Box::pin(self.claimed.first_login(host.machine, Identities::of(&state, step)));
        let opened = host.login.get_or_try_init(async || match host.planned.filter(|_| !is_moved) {
            Some(planned) => Ok(planned.connection.clone()),
            None => sign_in().await,
        });
        let login = opened.await?;
        let supplied = |recorded: &Snapshot| recorded.record(&server).and_then(Record::basis);
        if login.is_closed() && supplied(&state) != supplied(self.state) { sign_in().await } else { Ok(login.clone()) }
    }

    pub(super) async fn settle_copies(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        let is_ready = |machine: &Id<{ Kind::Machine }>| self.hosts.get(machine.name()).is_some_and(|host| host.runtime.initialized());
        let connectivity = self.connectivity(state);
        let unsettled = |connectivity: &Connectivity<'_>, process: &Address| {
            let lost = connectivity.reached(process).into_iter().filter(|machine| self.has_lost(Rules::Copies(process), machine.name()));
            connectivity.unruled(process, zirbana_firewall::Change::Set).into_iter().chain(lost).filter(is_ready).collect::<BTreeSet<_>>()
        };
        let differing = state.replicas.keys().chain(state.firewalls.keys()).unique().filter(|process| !unsettled(&connectivity, process).is_empty());
        let settling = differing.map(async |process| {
            let operation = process.operation();
            let settling = self.claimed.briefly([&operation], format!("settle the ports of {process}"), async |claimed| {
                let state = claimed.state();
                let connectivity = self.connectivity(&state);
                let refused = claimed.install_copies(&connectivity, process, zirbana_firewall::Change::Set, &unsettled(&connectivity, process)).await;
                DeploymentError::all(refused.into_iter().map(|(_, error)| error))
            });
            match Box::pin(settling).await {
                Err(DeploymentError::Store(StateFailure::Held { holder, .. })) => {
                    tracing::info!(%process, %holder, "leaves the ports of its copies to the next apply, as somebody works on them");
                    Ok(())
                }
                settled => settled,
            }
        });
        DeploymentError::all(join_all(settling).await.into_iter().filter_map(Result::err))
    }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, claimed, project) = (self.host(name)?, &self.claimed, &self.claimed.project);
        let id = &host.machine.id;
        let within = operation_timeout(&step.change.address);
        let connection = self.login(host, step).await?;
        claimed.enroll(host.machine, self.state, &connection).await?;
        claimed.release_departed(&claimed.state(), id, &connection.clone().into(), within).await?;
        let workloads = GpuWorkloads::new(project, self.placement.runs_on(id));
        let current = host.planned.filter(|_| workloads.is_empty()).and_then(|planned| planned.current(claimed.claim.lease()));
        let (connection, Engine { docker, daemon, observed }) = match current {
            Some(engine) => (connection, engine.clone()),
            None => {
                let connection = prepare_docker(connection, within / 2).await?;
                let (facts, engine) = Box::pin(claimed.observe_host(&connection, Some(&workloads))).await?;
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
        let memory = self.admit(name)?;
        let registries = facts.lacks_registries().then(|| claimed.reachable_registries());
        OptionFuture::from(registries.as_ref().map(|registries| allow_registries(&connection, registries))).await.transpose()?;
        let placing = (step.change.recorded && planned.is_some_and(|planned| planned.upkeep.is_some())).then(async || {
            step.admit().await?;
            claimed.place_upkeep(&connection, &host.machine.upkeep, within).await
        });
        OptionFuture::from(placing).await.transpose()?;
        let machine = zirbana_machine::Machine::from(connection.clone());
        let opening = step.change.recorded.then(async || {
            step.admit().await?;
            let state = claimed.state();
            let connectivity = self.connectivity(&state);
            self.admit_connections(&connectivity).await?;
            let (change, policy) = (zirbana_firewall::Change::Open, connectivity.host_policy(host.machine, facts.ssh_port(connection.config().port)));
            let is_lost = policy != zirbana_firewall::Policy::NONE && self.has_lost(Rules::Host, name);
            if is_lost { claimed.install(Rules::Host, host.machine, &machine, change, &policy).await } else { claimed.rule(Rules::Host, host.machine, &machine, change, &policy).await }
        });
        let opened = OptionFuture::from(opening).await.transpose()?.filter(|policy| *policy != zirbana_firewall::Policy::NONE);
        let firewall = opened.or_else(|| step.outputs_of::<work::machines::Runtime>()?.firewall.clone());
        let outputs = Outputs::of::<work::machines::Runtime>(HostRuntime { engine: engine.map(str::to_owned), firewall });
        OptionFuture::from(claimed.environment.is_observed().then(|| collection::persistent_journal(&machine))).await.transpose()?;
        let recovery = claimed.claim.fenced(Docker::connect(docker.host().clone())?.project(project, docker.concurrency)).with_request_timeout(Ready::within().into());
        let docker = claimed.claim.fenced(docker);
        let accelerators = facts.accelerators();
        let devices = accelerators.map(|held| workloads.claim(name, &held.inventory)).transpose()?.unwrap_or_default();
        let state = claimed.state();
        let connectivity = self.connectivity(&state);
        let is_member = |instance: &Instance<Hosting>| self.state.is_replicated(instance) && (instance.hosting.runs_on(name) || connectivity.consumers(instance).contains(id));
        let is_supervised = self.duties(host, &state).is_needed()
            || self.placement.resources.instances.iter().any(is_member)
            || self.placement.runs_on(id).any(|(run, _)| run.trigger.is_deferred() && self.includes(&(&run.process.app).into()))
            || host.containers.iter().any(|unit| unit.run == Run::Manual || matches!(unit.lifetime, Lifetime::Expiring { .. }));
        let daemons = self.placement.resources.daemons.iter().filter(|unit| unit.on == *id && self.readiness(&(&unit.id).into()) == Readiness::Ready);
        let probed = daemons.filter(|unit| matches!(unit.keep.ready, Some(zirbana::daemon::Readiness::Probe(_)))).map(|unit| unit.scope);
        let scopes = probed.chain(is_supervised.then_some(Scope::System)).collect::<BTreeSet<_>>();
        let installing = OptionFuture::from((!scopes.is_empty()).then(async || {
            let destination = Destination::read(&machine, name).await?;
            let release = claimed.host.engine.release(name, &destination.architecture).await?;
            step.admit().await?;
            install(&manager(machine, &destination.home), &release, &scopes).await?;
            Ok::<_, DeploymentError>((destination, release.version))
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
            Ok::<_, DeploymentError>(if is_replacing || !is_joined { docker.observe().await? } else { observed })
        };
        let (joined, installed) = tokio::join!(Box::pin(settling), Box::pin(installing));
        let (observed, installed) = both(joined, installed.transpose())?;
        let placed = state.placed_replicas(&self.placement);
        let is_left = |replica: &Replica| {
            let is_unplaced = self.placement.refused.is_empty() && !placed.contains(replica);
            is_unplaced && replica.machine() == Some(name) && claimed.claim.writes(&replica.owner) && state.services.server(&replica.owner).is_none()
        };
        claimed.claim.update(|next| Ok::<_, DeploymentError>(next.forget_gone(&observed, is_left))).await?;
        let ready = state.retained(&OpenJobs::Unread).iter().flat_map(|release| release.containers(name)).map(str::to_owned).collect();
        let serving = state.replicas.values().flat_map(Replicas::serving).filter(|(_, member)| member.on.try_as_machine_ref() == Some(id));
        let serving = serving.map(|(name, member)| member.container(name).to_owned()).chain(state.backends().remove(&id.clone().into()).unwrap_or_default()).collect();
        let desired = Desired { ready, ..launching(&observed, serving) };
        drop(host.runtime.set(Runtime { connection, docker, recovery, daemon, devices, observed, desired, memory, installed }));
        Ok(outputs)
    }

    fn admit(&self, name: &Name) -> Result<BTreeMap<Address, Size>, DeploymentError> {
        let observed = self.hosts.iter().filter(|(known, host)| **known == name || host.runtime.initialized() || self.is_known(known));
        let observed = observed.filter_map(|(&known, host)| Some((known, host.facts()?, host.runtime.get().map(|runtime| &runtime.observed))));
        let (evidence, _) = demand::evidence(&self.claimed.project, observed, Some(self.state));
        let state = self.claimed.state();
        let connectivity = self.connectivity(&state);
        let evidence = Evidence { hosts: connectivity.hosts.hosts().cloned().collect(), ..evidence };
        let pending = |peer: &Address| peer.root().try_as_machine_ref().is_some_and(|peer| !evidence.machines.contains_key(peer));
        let here = Address::from(Segment::Machine(name.clone()));
        let concerns = |conflict: &PlacementConflict| match conflict {
            PlacementConflict::Count { workload, .. } => self.placement.allocations().any(|held| held.machine.name() == name && held.workload == workload),
            PlacementConflict::Unreachable { machine, .. } if machine == name =>
                !self.placement.joined.iter().any(|(source, target)| *source == here && pending(target) || *target == here && pending(source)),
            _ => conflict.machine() == Some(name),
        };
        let admission = self.placement.admit(&evidence);
        match admission.result {
            Err(PlanError::Conflicts(conflicts)) => NEVec::try_from_vec(conflicts.into_iter().filter(concerns).collect()).map_or(Ok(()), |held| Err(PlanError::Conflicts(held))),
            result => result,
        }?;
        Ok(admission.memory.into_iter().filter_map(|(instance, budgets)| Some((instance, budgets.into_iter().find(|(machine, _)| machine.name() == name)?.1))).collect())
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
        let volume = self.placement.resources.volumes.iter().find(|volume| volume.id.name() == name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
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
        DeploymentError::all(prepared.into_iter().chain(claimed).filter_map(Result::err))
    }

    pub(super) async fn provide_volume(&self, volume: &Volume<Assignment>, on: &Id<{ Kind::Machine }>, request: uuid::Uuid) -> Result<(), DeploymentError> {
        let Runtime { connection, docker, observed, .. } = self.host(on.name())?.ready()?;
        let machine = zirbana_machine::Machine::from(connection.clone());
        containers::volumes::Declaration { docker, observed, volume, request, on: Some(on), machine: &machine, home: EngineHome::System }.provide(self.claimed.claim).await
    }

    // --- [SERVICES]

    pub(super) fn requests(&self, host: &'run Host<'run>) -> (Vec<ServiceRequest<'run>>, Vec<(Address, DeploymentError)>) {
        ServiceRequest::resolve(&host.instances, &self.deployment.artifacts.schemas, |owner| self.includes(owner))
    }

    pub(super) fn services<'step>(&'step self, host: &'step Host<'run>, requests: Vec<ServiceRequest<'step>>) -> Result<Services<'step, MachineSite<'step, 'run>>, DeploymentError> {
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
            requests,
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
        let (requests, refused) = self.requests(host);
        refused.into_iter().filter(|(owner, _)| owner.kind() == Kind::Instance && !is_replicated(owner)).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let services = self.services(host, requests.into_iter().filter(|request| !is_replicated(&request.source.address())).collect())?;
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
        leading.unwrap_or_else(|error| tracing::warn!(machine = %on, error = %Report::new(error), "programs there do not reach every process they call yet"));
        Ok(())
    }

    pub(super) async fn copy_data(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let create = async |owners: &BTreeSet<Address>| {
            let schemas = self.deployment.artifacts.schemas.without_files();
            let hosts = self.hosts.values().filter(|host| host.instances.iter().flat_map(|instance| &instance.shares).any(|share| owners.contains(&share.owner)));
            let creating = hosts.map(async |host| {
                let (requests, refused) = ServiceRequest::resolve(&host.instances, &schemas, |owner| owners.contains(owner));
                DeploymentError::all(refused.into_iter().filter(|(owner, _)| owners.contains(owner)).map(|(owner, error)| error.at(owner)))?;
                let exchange = self.exchange(host.instances.iter().map(Instance::name)).await;
                Claimed::new(&self.services(host, requests)?, self.claimed.claim).create(&exchange, owners).await
            });
            DeploymentError::all(join_all(creating).await.into_iter().filter_map(Result::err))
        };
        self.claimed.fill_preview(self.review.original, &self.placement.resources.instances, step, create).await
    }

    async fn contents(
        &self,
        on: &Name,
        instance: &Instance<Hosting>,
        exchange: &MessageExchange,
        settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>,
    ) -> Result<Reconciled, DeploymentError> {
        let host = self.host(on)?;
        let (requests, refused) = self.requests(host);
        let failed = refused.into_iter().filter(|(owner, _)| instance.shares.iter().any(|share| share.owner == *owner));
        match &settled {
            Some(settled) => failed.for_each(|(owner, error)| settled(&owner, Err(error))),
            None => DeploymentError::all(failed.map(|(_, error)| error))?,
        }
        let retires = settled.is_none();
        Claimed::new(&self.services(host, requests)?, self.claimed.claim).contents(instance.name(), exchange, retires, settled).await
    }

    // --- [DATABASES]

    pub(super) fn apart_from_writer(&self, address: &Address) -> Option<&Id<{ Kind::Machine }>> {
        let (state, instance) = (self.claimed.state(), self.placement.instance(address)?);
        let writer = state.writer_of(instance)?;
        self.review.machine().map(|cut| cut.machine).filter(|machine| *machine != writer)
    }

    pub(super) async fn database(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let name = instance.name();
        let left = |leaves: bool| self.leaving.lock().extend(leaves.then(|| address.clone()));
        let state = self.claimed.claim.with_current_writers().await?;
        if let Some(on) = state.writer_of(instance) {
            if self.review.is_recovery() {
                return Ok(());
            }
            if let Some(returning) = self.apart_from_writer(address) {
                return Ok(step.bounded(self.lead_from(instance, returning)).await?);
            }
            let (exchange, is_routed, settled) = (self.exchange([name]).await, state.is_routed(instance), Mutex::new(Vec::new()));
            let settle = |owner: &Address, result: Result<(), DeploymentError>| match result {
                Ok(()) if is_routed => settled.lock().push(owner.clone()),
                result => settle_share(step, &exchange, owner, result),
            };
            let filling = async {
                OptionFuture::from(is_routed.then(|| self.place_poolers(instance))).await.transpose()?;
                let Reconciled { leaves_databases, changes, .. } = self.contents(on.name(), instance, &exchange, Some(settle)).await?;
                OptionFuture::from(is_routed.then(|| self.route_connections(instance))).await.transpose()?;
                self.follow(instance, changes).await?;
                Ok::<_, DeploymentError>(leaves_databases)
            };
            let filled = step.bounded(Box::pin(filling)).await??;
            settled.into_inner().iter().for_each(|owner| settle_share(step, &exchange, owner, Ok(())));
            left(filled);
            return Ok(());
        }
        let (change, runtime) = (self.inventory.managed.get(name).ok_or_else(|| PlanError::unrecorded(name))?, address.child(Segment::Runtime));
        let environment = self.claimed.environment;
        let shut_out = change.configuration.machines(environment).filter(|machine| state.availability(machine).retains_work() && !state.admits(environment, &runtime, &(&machine.id).into()));
        let admitting = stream::iter(shut_out).then(async |machine| self.claimed.admit_machine(machine, [&change.configuration], &state).await);
        if let Vacancy::Waiting { reason } = step.bounded(Box::pin(admitting.try_collect::<Vec<_>>())).await??.into_iter().collect() {
            return Err(refused(address, reason));
        }
        let exchange = self.exchange([name]).await;
        let settle = |owner: &Address, result: Result<(), DeploymentError>| settle_share(step, &exchange, owner, result);
        let Reconciled { leaves_databases, .. } = Box::pin(self.claimed.share_hosted_server(change, instance, &exchange, |owner| self.includes(owner), Some(settle), step)).await?;
        left(leaves_databases);
        Ok(())
    }

    pub(super) async fn release_server(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        self.release_shares(instance, step).await?;
        let context = self.claimed.context();
        step.bounded(Box::pin(context.discard_moved_databases(instance.name()))).await?
    }

    async fn release_shares(&self, instance: &Instance<Hosting>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claimed.claim.with_current_writers().await?;
        let (unclaimed, leaves) = (unclaimed(instance, &state), self.leaving.lock().contains(&instance.address()));
        let passes = state.services.is_passing(instance);
        match (state.writer_of(instance), self.inventory.managed.get(instance.name())) {
            _ if unclaimed.is_empty() && !leaves && !passes => return Ok(()),
            _ if self.apart_from_writer(&instance.address()).is_some() => return Ok(()),
            (Some(on), _) => {
                let exchange = self.exchange([instance.name()]).await;
                let Reconciled { changes, .. } = step.bounded(Box::pin(self.contents(on.name(), instance, &exchange, None::<fn(&Address, Result<(), DeploymentError>)>))).await??;
                step.bounded(self.follow(instance, changes)).await??;
                let host = self.host(on.name())?;
                let services = self.services(host, Vec::new())?;
                step.bounded(Box::pin(Claimed::new(&services, self.claimed.claim).end_former_logins(instance.name()))).await??;
            }
            (None, Some(change)) if change.object.is_some() => {
                let exchange = self.exchange([instance.name()]).await;
                let settled = None::<fn(&Address, Result<(), DeploymentError>)>;
                Box::pin(self.claimed.share_hosted_server(change, instance, &exchange, |owner| self.includes(owner), settled, step)).await?;
                let ended = state.unheld_logins(instance.name());
                if !ended.is_empty() {
                    let ending = async |server: Administration<'_>| server.change_logins(self.claimed.claim, &ended, Change::End(Direction::Forward), Some((instance, &exchange))).await;
                    Box::pin(self.claimed.administer(self.claimed.claim.into(), instance.name(), ending)).await?;
                    self.claimed.claim.end_former_logins(instance.name(), &ended).await?;
                }
            }
            (None, _) => return Ok(()),
        }
        if unclaimed.is_empty() {
            return Ok(());
        }
        let revoked = self.claimed.claim.update(|next| {
            let server = next.services.instances.get_mut(instance.name()).ok_or_else(|| PlanError::unrecorded(instance.name()))?;
            server.credentials.revoked.extend(unclaimed);
            Ok::<_, DeploymentError>(())
        });
        revoked.await
    }

    // --- [SUPERVISION]

    fn duties<'held>(&'held self, host: &'held Host<'run>, state: &'held Snapshot) -> HostDuties<'held> {
        let machine = &host.machine.id;
        let serves = self.serves(&self.placement, machine.name());
        HostDuties { operator: &self.claimed, placement: &self.placement, state, machine, entrances: &self.entrances, instances: &host.instances, serves }
    }

    pub(super) async fn supervise(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (id, runtime, state, complete) = (&host.machine.id, host.ready()?, self.claimed.state(), self.is_complete());
        let machine = zirbana_machine::Machine::from(runtime.connection.clone());
        let Destination { home, architecture } = match &runtime.installed {
            Some((destination, _)) => destination.clone(),
            None => Destination::read(&machine, name).await?,
        };
        let units = ProjectServices::new(&self.claimed, manager(machine, &home), Some(id));

        // --- [DECLARED]

        let exchange = self.exchange(host.instances.iter().map(Instance::name)).await;
        let assigned = self.duties(host, &state);
        let connectivity = self.connectivity(&state);
        let relaying = assigned.serves.then(async || {
            let relays = RelayHost { exchange: &exchange, connectivity: &connectivity, machine: id };
            let (relay, given) = relays.relay(Some(&units.manager.machine)).await?;
            self.record_paths(&relays.caller(), &id.into(), &given).await?;
            Ok(relay)
        });
        let relay = OptionFuture::from(relaying).await.unwrap_or(Ok(None));
        let selects = |owner: &Address| self.readiness(owner) == Readiness::Ready;
        let programs = units.programs(&self.placement.resources.daemons, selects);
        let (mut duties, programs) = tokio::join!(Box::pin(assigned.read(relay, &units.manager, &architecture)), programs);
        let (Programs { daemons: here, services: declared, failures }, unlocated) = programs.map_or_else(|error| (Programs::default(), Some(error)), |programs| (programs, None));
        let blocked = failures.into_iter().filter(|(owner, _)| selects(owner)).map(|(owner, error)| {
            step.settle_part(&owner, Err(error));
            owner
        });
        let blocked = blocked.collect::<BTreeSet<_>>();
        let deferred = here.iter().filter(|daemon| self.claimed.values().is_bound(daemon)).map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        step.admit().await?;

        // --- [OBSERVERS]

        duties.remove(&HostDuty::Monitor);
        let beside = declared.into_iter().chain(duties.values().filter_map(|service| service.as_ref().ok()?.clone())).collect::<Vec<_>>();
        let observer = runtime.installed.as_ref().map(|(_, version)| assigned.observer(&units.manager, version, &beside, complete));
        let observer = OptionFuture::from(observer).await.transpose().map(Option::flatten);
        let services = beside.into_iter().chain(observer.as_ref().ok().into_iter().flatten().cloned()).collect::<Vec<_>>();
        duties.insert(HostDuty::Monitor, observer);

        // --- [CHANGES]

        let is_included = |daemon: &Id<{ Kind::Daemon }>| match HostDuty::try_from(daemon.name()).ok().and_then(|duty| duties.get(&duty)) {
            Some(Ok(service)) => service.is_some() || complete,
            Some(Err(_)) => false,
            None => {
                let address = Address::from(daemon);
                let is_settled = unlocated.is_none() && !deferred.contains(&daemon) && !blocked.contains(&address);
                is_settled && selects(&address) && !self.keeps(&address) && (complete || here.iter().any(|located| located.id == *daemon))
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
        let machine = zirbana_machine::Machine::from(self.host(daemon.on.name())?.ready()?.connection.clone());
        let home = Destination::read(&machine, daemon.on.name()).await?.home;
        let units = ProjectServices::new(&self.claimed, manager(machine.clone(), &home), Some(&daemon.on));
        let Programs { services, failures, .. } = units.programs(&self.placement.resources.daemons, |address| address == owner).await?;
        DeploymentError::all(failures.into_values())?;
        let (trust, values) = (trust(EngineHome::new(daemon.scope, &home), &self.claimed.project), self.claimed.values());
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
        let observed = docker.observe().await?;
        let (replacing, declared) = (observed.replacing(), host.containers.iter().map(|container| project.container_name(container.id.name())).collect::<BTreeSet<_>>());
        let replaced = observed.containers.iter().filter(|container| replacing.contains(container.name.as_str()) && declared.contains(&container.name));
        let workloads = host.containers.iter().map(|container| Address::from(&container.id)).filter(|owner| self.state.publication(owner).is_some() || self.placement.is_routed(owner));
        self.settle_routes(&workloads.collect()).await?;
        let settled = join_all(replaced.map(async |container| docker.settle(&container.id, Handover::Complete).await)).await;
        DeploymentError::all(settled.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
        if self.unclaimed(name).is_empty() {
            return Ok(());
        }
        let state = self.claimed.state();
        let kept = self.units_beside(&self.read_exchange().await.awaited()).into_iter().chain(state.router_units(project)).collect();
        let services = Services { kept: &kept, ..self.services(host, self.requests(host).0)? };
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

fn settle_share(step: &Step<'_, Infrastructure, DeploymentError>, exchange: &MessageExchange, owner: &Address, result: Result<(), DeploymentError>) {
    if result.is_err() || !exchange.moves(owner) {
        settle(step, owner, result);
    }
}
