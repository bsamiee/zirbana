use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::{Arc, nonpoison::Mutex};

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
use zirbana::machine::Machine;
use zirbana::names::{Key, Name};
use zirbana::quantities::Size;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::published_ports;
use zirbana_docker::{Docker, DockerError, Project, projects::Observation, projects::replacement::Handover};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_placement::{PlacementConflict, PlanError, scheduling};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_reachability::paths::Path;
use zirbana_service_manager::Manager;
use zirbana_service_manager::supervision::Scope;
use zirbana_state::StateFailure;

use super::Deploying;
use crate::application::configuration::{Connected, Surroundings};
use crate::application::container::process_name;
use crate::application::copies::open_jobs;
use crate::application::launching;
use crate::changes::{self, operation_timeout};
use crate::containers::{self, ContainerHost, Routed};
use crate::continuity::previews;
use crate::definition::values::{Inputs, Program, Unstarted, Values};
use crate::errors::{both, refused};
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{Destination, install};
use crate::machines::daemons::{ProjectServices, located, manager, related, service, trust};
use crate::machines::hosts::{self, Engine, Facts, GpuWorkloads, Provision, Reached};
use crate::machines::storage::{self, reserved};
use crate::machines::{allow_registries, configuration, filesystems, prepare_docker, registries, servers, supervisor};
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::hosts::Reported;
use crate::network::ingress::{self, Entrances};
use crate::observation::collection;
use crate::observation::duties::HostDuties;
use crate::observation::monitoring;
use crate::plan::Deployment;
use crate::plan::graph::{Planning, Readiness};
use crate::plan::inventory::demand;
use crate::plan::resources;
use crate::releases::retention;
use crate::services::containers::ServiceLifetime;
use crate::services::hosted::{Arrival, Shared, share, unclaimed};
use crate::services::ports::{Operations, assigned, settle, start, unmounted};
use crate::services::postgres::Reconciled;
use crate::services::postgres::queues::exchange::{MessageExchange, uses_messaging};
use crate::services::postgres::queues::relays::{Relay, RelayHost};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::{Administration, Filled, ServiceTarget, Services};
use crate::state::availability::Vacancy;
use crate::state::release::Replica;
use crate::state::replicas::Replicas;
use crate::state::retention::OpenJobs;
use crate::state::volumes::stamp;
use crate::state::work::machines::HostRuntime;
use crate::state::work::routes::Exposure;
use crate::state::work::storage::ReservedAddress;
use crate::state::work::{self, Infrastructure, Resource, Settled};
use crate::state::{Identities, Snapshot};
use crate::{DeploymentError, continuity};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Target {
    pub instances: Vec<Instance>,
    pub containers: Vec<Container<Lifecycle<NonZero<u16>>>>,
}

pub(super) struct Host<'run> {
    pub machine: &'run Machine,
    pub target: Target,
    pub runtime: OnceCell<Runtime>,
    pub standing: Option<&'run Reached>,
    facts: Option<&'run Facts>,
    login: OnceCell<zirbana_ssh::Client>,
}

pub(super) struct Runtime {
    pub connection: zirbana_ssh::Client,
    pub docker: Docker,
    pub recovery: Docker,
    pub daemon: zirbana_docker::Daemon,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub observed: Observation,
    pub policy: zirbana_docker::projects::plan::Policy,
    pub facts: Option<Facts>,
    memory: BTreeMap<Address, Size>,
    pub installed: Option<(Destination, String)>,
}

impl Runtime {
    pub(super) async fn remove(&self, project: &Project, unit: &str, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        self.docker.stop(unit).await?;
        let held = self.docker.container(unit).await?;
        Ok(self.docker.remove_each(project, held.iter().map(|held| held.id.as_str()), bound).await?)
    }
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, deployment: &'run Deployment<'run>, planning: &Planning<'run>) -> Self {
        let assignment = &deployment.assignment;
        let resources = &assignment.placement.resources;
        let instances = resources.instances.iter().filter(|instance| deployment.refusals.of(&instance.address()).is_none()).filter_map(|instance| instance.on(machine.id.name()));
        let containers = resources.containers.iter().filter(|container| container.on == machine.id && planning.readiness(&(&container.id).into()) == Readiness::Ready);
        let target = Target { instances: instances.collect(), containers: containers.map(|container| Container { on: (), ..container.clone() }).collect() };
        let (name, observed) = (machine.id.name(), &planning.inventory.machines);
        let is_reconnecting = planning.way(name).filter_map(|step| observed.get(step)?.provision).any(Provision::is_reconnecting);
        let (runtime, login) = Default::default();
        Self { machine, target, runtime, standing: assignment.machines.get(name).filter(|_| !is_reconnecting), facts: observed.get(name).and_then(|held| held.host.as_ref()), login }
    }

    pub(super) fn facts(&self) -> Option<&Facts> { self.runtime.get().and_then(|runtime| runtime.facts.as_ref()).or(self.facts) }

    pub(super) fn reported(&self) -> Result<(&zirbana_ssh::Client, &Facts), DeploymentError> { Ok((&self.ready()?.connection, self.facts().ok_or_else(|| self.unprepared())?)) }

    pub(super) fn ready(&self) -> Result<&Runtime, DeploymentError> { self.runtime.get().ok_or_else(|| self.unprepared()) }

    fn unprepared(&self) -> DeploymentError { servers::unsupported(self.machine, "the host is not prepared") }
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

    fn address(&self, machine: &Machine) -> Option<String> {
        let host = self.hosts.get(machine.id.name())?;
        host.runtime.get().map(|runtime| runtime.connection.host().to_owned()).or_else(|| Reached::host(machine, host.standing))
    }

    pub(super) fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String> { self.named.machines.iter().filter_map(|machine| Some((machine.id.clone(), self.address(machine)?))).collect() }

    pub(super) fn values(&self) -> Values<'_> { Values { document: self.operator.document, environment: Some(self.named), secrets: &self.operator.held.names } }

    async fn environment(&self, host: &Host<'_>, program: &Program<'_>, trust: Option<String>) -> Result<Inputs, DeploymentError> {
        self.supplied(host, program.owner(), program.connections(), trust, |connected| program.resolve(connected)).await
    }

    pub(super) async fn supplied<'request, T>(
        &self,
        host: &Host<'_>,
        owner: &Address,
        requests: impl IntoIterator<Item = (&'request App, &'request Key)>,
        trust: Option<String>,
        read: impl FnOnce(&Connected<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (state, runtime, id) = (self.claim.state(), host.ready()?, &host.machine.id);
        let (connectivity, on) = (self.connectivity_with(&state, |_| None), Address::from(id));
        let surroundings = Surroundings { values: self.values(), connectivity: &connectivity, grants: &self.grants, addresses: self.addresses() };
        let (supplied, given) = surroundings.connect((id, &runtime.connection, &runtime.docker), owner, requests, trust, read).await?;
        self.record_paths(owner, &on, &given).await?;
        Ok(supplied)
    }

    pub(super) async fn record_paths(&self, caller: &Address, on: &Address, given: &BTreeMap<Address, Path<Address>>) -> Result<(), DeploymentError> {
        if given.is_empty() && !self.claim.state().paths.contains_key(caller) {
            return Ok(());
        }
        let giving = self.claim.update(|next| {
            next.paths.entry(caller.clone()).or_default().add(on, given);
            Ok::<_, DeploymentError>(())
        });
        giving.await
    }

    // --- [CONNECTIONS]

    pub(super) async fn login(&self, host: &Host<'_>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<zirbana_ssh::Client, DeploymentError> {
        let (state, server) = (self.claim.state(), Address::from(&host.machine.id));
        let is_moved = self.way(host.machine.id.name()).any(|hop| self.machines.get(hop).is_some_and(|reached| state.is_former_address(hop, reached.connection.host())));
        let sign_in = || Box::pin(servers::first_login(&self.connections, host.machine, Identities::of(&state, step)));
        let opened = host.login.get_or_try_init(async || match host.standing.filter(|_| !is_moved) {
            Some(planned) => Ok(planned.connection.clone()),
            None => sign_in().await,
        });
        let login = opened.await?;
        let supplied = |recorded: &Snapshot| recorded.record(&server).and_then(Record::basis);
        if login.is_closed() && supplied(&state) != supplied(self.state) { sign_in().await } else { Ok(login.clone()) }
    }

    fn observations(&self) -> impl Iterator<Item = (&Name, &Facts, Option<&Observation>)> {
        self.hosts.iter().filter(|(name, host)| host.runtime.initialized() || self.is_known(name)).filter_map(|(&name, host)| {
            let observed = host.runtime.get().map(|runtime| &runtime.observed);
            Some((name, host.facts()?, observed))
        })
    }

    pub(super) fn connectivity_with<'held>(&'held self, state: &'held Snapshot, refreshed: impl Fn(&Name) -> Option<&'held Facts>) -> Connectivity<'held> {
        let current = |name: &Name| refreshed(name).or_else(|| self.hosts.get(name)?.facts());
        Connectivity::new((self.operator.document, self.named, &self.operator.project), (&self.placement, state, self.inventory), current)
    }

    pub(super) async fn settle_paths(&self) -> Result<(), DeploymentError> {
        let settling = self.claim.update(|next| {
            next.settle_paths();
            Ok::<_, DeploymentError>(())
        });
        settling.await
    }

    pub(super) async fn settle_copies(&self, state: &Snapshot) -> Result<(), DeploymentError> {
        let is_reached = |machine: &Id<{ Kind::Machine }>| self.hosts.get(machine.name()).is_some_and(|host| host.runtime.initialized());
        let unsettled = |connectivity: &Connectivity<'_>, process: &Address| configuration::unsettled(connectivity, process).into_iter().filter(is_reached).collect::<BTreeSet<_>>();
        let connectivity = self.connectivity_with(state, |_| None);
        let differing = state.replicas.keys().chain(state.firewalls.keys()).unique().filter(|process| !unsettled(&connectivity, process).is_empty());
        let settling = differing.map(async |process| {
            let operation = process.operation();
            let settling = self.operator.briefly(self.claim, &operation, format!("settle the ports of {process}"), async |claim| {
                let state = claim.state();
                let connectivity = self.connectivity_with(&state, |_| None);
                let refused = configuration::rule((&self.connections, claim, &connectivity), (process, &unsettled(&connectivity, process)), configuration::settle_copies).await;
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

    pub(super) async fn exposure(&self, host: &Host<'_>) -> Result<Exposure, DeploymentError> {
        let (id, state) = (&host.machine.id, self.claim.state());
        let server = self.connections.server(host.machine, (&*state).into()).await?;
        let reserved = reserved(self.named, id).map(|address| state.outputs::<ReservedAddress>(&address)?.details.ip).collect();
        let connectivity = self.connectivity_with(&state, |_| None);
        let public = Reported { facts: host.facts(), server: server.as_ref() }.public(host.machine).unwrap_or_default();
        let exposure = connectivity.hosts.host(&id.into()).and_then(|located| Exposure::new((self.named, &self.placement.routes), located, id, public, reserved));
        exposure.ok_or_else(|| servers::unsupported(host.machine, "did not report the addresses its routes would answer on"))
    }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let id = &host.machine.id;
        let within = operation_timeout(&step.change.address);
        let connection = self.login(host, step).await?;
        self.connections.enroll(self.claim, host.machine, self.state, &connection).await?;
        filesystems::exports::withdraw_departed(&self.claim.state(), name, &connection.clone().into(), within).await?;
        storage::attachments::unmount_departed(self.named, &self.claim.state(), id, &connection.clone().into(), within).await?;
        let workloads = GpuWorkloads::new(self.placement.runs_on(id), |process, replica| process_name(project, process.app.name(), &process.process, replica));
        let declared = registries(self.operator.document);
        let standing = host.standing.filter(|_| workloads.is_empty()).and_then(|planned| planned.current(self.claim.lease()));
        let (connection, refreshed, Engine { docker, daemon, observed }) = match standing {
            Some(engine) => (connection, None, engine.clone()),
            None => {
                let connection = prepare_docker(connection, within / 2).await?;
                let (facts, engine) = Box::pin(hosts::observe(&connection, Some((project, &workloads, &declared)), self.bound)).await?;
                (connection, Some(facts), engine.ok_or_else(|| servers::unsupported(host.machine, "Docker stopped answering during preparation"))?)
            }
        };
        let facts = refreshed.as_ref().or(host.facts).ok_or_else(|| host.unprepared())?;
        let engine = daemon.info.id.as_deref().filter(|value| !value.is_empty());
        let planned = work::machines::Runtime::work(&step.request.work);
        if planned.and_then(|planned| planned.engine.id()).is_some_and(|planned| Some(planned) != engine) {
            return Err(servers::unsupported(host.machine, "the Docker engine changed after planning"));
        }
        let memory = self.admit(name, facts)?;
        OptionFuture::from(facts.lacks_registries().then(|| allow_registries(&connection, &declared))).await.transpose()?;
        let upkeep = &host.machine.upkeep;
        let placing = (step.change.recorded && planned.is_some_and(|planned| planned.upkeep.is_some())).then(async || {
            step.admit().await?;
            configuration::place(&connection, upkeep, project, within).await
        });
        OptionFuture::from(placing).await.transpose()?;
        let machine = zirbana_machine::Machine::from(connection.clone());
        let opening = step.change.recorded.then(async || {
            step.admit().await?;
            let state = self.claim.state();
            let connectivity = self.connectivity_with(&state, |known| (known == name).then_some(facts));
            self.admit_connections(&connectivity).await?;
            configuration::open_firewall(self.claim, &connectivity, host.machine, (&connection, facts)).await
        });
        let opened = OptionFuture::from(opening).await.transpose()?.flatten();
        let firewall = opened.or_else(|| step.outputs_of::<work::machines::Runtime>()?.firewall.clone());
        let outputs = work::machines::Runtime::complete(HostRuntime { engine: engine.map(str::to_owned), firewall }, ());
        OptionFuture::from(self.named.is_observed().then(|| collection::persistent_journal(&machine))).await.transpose()?;
        let recovery = self.claim.fenced(Docker::connect(docker.host().clone())?).with_request_timeout(Ready::within().into());
        let docker = self.claim.fenced(docker);
        let accelerators = facts.accelerators();
        let devices = accelerators.map(|held| workloads.claim(name, &held.inventory)).transpose()?.unwrap_or_default();
        let state = self.claim.state();
        let serves = self.serves(&self.placement, name)
            && (host.target.instances.iter().any(|instance| uses_messaging(instance, &state.services))
                || self.placement.relays.values().any(|on| on.contains(id))
                || continuity::schedule::requires_writer(self.named, &host.target.instances, continuity::schedule::volumes(&self.placement, id))
                || continuity::schedule::requires_pruning(self.named, &state, id));
        let connectivity = self.connectivity_with(&state, |known| (known == name).then_some(facts));
        let is_member = |instance: &Instance<Hosting>| self.state.is_replicated(instance) && (instance.hosting.runs_on(name) || connectivity.consumers(instance).contains(id));
        let is_supervised = serves
            || self.placement.resources.instances.iter().any(is_member)
            || supervisor::Settings::new(project, &self.placement, id).is_some()
            || monitoring::needed(self.named, id, &self.entrances)
            || self.placement.runs_on(id).any(|(run, _)| run.trigger.is_deferred() && self.includes(&(&run.process.app).into()))
            || host.target.containers.iter().any(|unit| unit.run == Run::Manual || matches!(unit.lifetime, Lifetime::Expiring { .. }));
        let daemons = self.placement.resources.daemons.iter().filter(|unit| unit.on == *id && self.selects_daemon(&(&unit.id).into()));
        let probed = daemons.filter(|unit| matches!(unit.keep.ready, Some(zirbana::daemon::Readiness::Probe(_)))).map(|unit| unit.scope);
        let scopes = probed.chain(is_supervised.then_some(Scope::System)).collect::<BTreeSet<_>>();
        let installing = OptionFuture::from((!scopes.is_empty()).then(async || {
            let destination = Destination::read(&machine, name).await?;
            let release = self.host.engine.release(name, &destination.architecture).await?;
            step.admit().await?;
            install(&manager(machine, &destination.home), &release, &scopes).await?;
            Ok::<_, DeploymentError>((destination, release.version))
        }));
        let settling = async {
            let (is_replacing, bridge) = (!observed.replacing().is_empty(), project.network());
            if is_replacing {
                docker.recover_replacements(project, |unit| self.owns(name, unit)).await?;
            }
            let is_joined = observed.networks.iter().any(|held| held.name.as_ref() == Some(&bridge.name)) || self.placement.runs_on(id).next().is_none();
            if !is_joined {
                docker.ensure_network(&project.namespace, bridge).await?;
            }
            Ok::<_, DeploymentError>(if is_replacing || !is_joined { docker.observe_project(project, self.bound).await? } else { observed })
        };
        let (joined, placed) = tokio::join!(Box::pin(settling), Box::pin(installing));
        let (observed, installed) = both(joined, placed.transpose())?;
        let ready = state.retained(&OpenJobs::Unread).iter().flat_map(|release| release.containers(name)).map(str::to_owned).collect();
        let serving = state.replicas.values().flat_map(Replicas::serving).filter(|(_, member)| member.on.try_as_machine_ref() == Some(id));
        let serving = serving.map(|(name, member)| member.container(name).to_owned()).chain(state.backends().remove(&id.clone().into()).unwrap_or_default()).collect();
        let policy = zirbana_docker::projects::plan::Policy { ready, ..launching(&observed, serving) };
        drop(host.runtime.set(Runtime { connection, docker, recovery, daemon, devices, observed, policy, facts: refreshed, memory, installed }));
        Ok(outputs)
    }

    fn admit(&self, name: &Name, facts: &Facts) -> Result<BTreeMap<Address, Size>, DeploymentError> {
        let hosts = self.observations().filter(|(known, ..)| *known != name).chain([(name, facts, None)]);
        let (evidence, _) = demand::evidence(&self.operator.project, hosts, Some(self.state));
        let state = self.claim.state();
        let connectivity = self.connectivity_with(&state, |known| (known == name).then_some(facts));
        let evidence = Evidence { hosts: connectivity.hosts.hosts().cloned().collect(), ..evidence };
        let pending = |peer: &Address| peer.root().try_as_machine_ref().is_some_and(|peer| !evidence.machines.contains_key(peer));
        let here = Address::from(Segment::Machine(name.clone()));
        let concerns = |conflict: &PlacementConflict| match conflict {
            PlacementConflict::Count { workload, .. } => self.placement.allocations().any(|held| held.machine.name() == name && held.workload == workload),
            PlacementConflict::Unreachable { machine, .. } if machine == name =>
                !self.placement.links.iter().any(|(source, target, _)| *source == here && pending(target) || *target == here && pending(source)),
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
        let state = &self.claim.state();
        let address = Address::from(Segment::Disk(name.clone()));
        let disk = self.named.disks.iter().find(|disk| disk.id.name() == name).ok_or_else(|| refused(&address, "the disk is not declared"))?;
        let host = self.host(disk.on.name())?.ready()?.connection.clone().into();
        let asset = storage::AssetWork::open(&address, self.named, &self.operator.accounts, Identities::of(state, step)).await?;
        let guest = step.bounded(asset.guest_disk()).await??;
        guest.prepare(&host, (&self.operator.document.backend, self.named.id.name()), state, step).await
    }

    // --- [VOLUMES]

    pub(super) async fn volume(&self, name: &Name, request: uuid::Uuid) -> Result<(), DeploymentError> {
        let volume = self.placement.resources.volumes.iter().find(|volume| volume.id.name() == name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        let state = self.claim.state();
        let volume = &*containers::volumes::standing(&state.volumes, volume);
        if let Some(filesystem) = volume.shared_filesystem() {
            return self.open_volume(volume, filesystem, request).await;
        }
        let machines = volume.on.iter().filter_map(ComputeTarget::try_as_machine_ref).filter(|on| self.prepares(&Address::from(*on)));
        let machines = machines.collect::<Vec<_>>();
        let clusters = volume.on.iter().filter_map(ComputeTarget::try_as_cluster_ref).collect::<Vec<_>>();
        (!machines.is_empty() || !clusters.is_empty()).ok_or_else(|| refused(&Address::from(&volume.id), "has no machine and no cluster to stand on"))?;
        let claiming = clusters.into_iter().map(async |cluster| {
            let namespace = self.connections.namespace_on(cluster, &self.claim.state(), Some(self.claim)).await?;
            containers::volumes::claims::ensure(self.claim, &namespace, cluster, volume).await
        });
        let preparing = machines.into_iter().map(async |on| {
            let runtime = self.host(on.name())?.ready()?;
            let machine = zirbana_machine::Machine::from(runtime.connection.clone());
            let host = containers::volumes::Host { name: Some(on), machine: &machine, home: EngineHome::System };
            containers::volumes::ensure(self.claim, &self.operator.project, &runtime.docker, &runtime.observed, volume, host, request).await
        });
        let (prepared, claimed) = tokio::join!(join_all(preparing), join_all(claiming));
        DeploymentError::all(prepared.into_iter().chain(claimed).filter_map(Result::err))
    }

    fn resolved(&self, host: &'run Host<'run>, schemas: &SchemaInputs, includes: impl Fn(&Address) -> bool) -> (Services<'run>, Vec<(Address, DeploymentError)>) {
        let memory = |instance: &Instance| host.runtime.get()?.memory.get(&instance.address()).copied();
        let (project, archiving, on) = (&self.operator.project, &self.deployment.artifacts.archiving, &host.machine.id);
        let former = self.state.work(&scheduling::proxy(on).child(Segment::Runtime)).and_then(work::servers::Server::work).map_or_default(|proxy| proxy.fronts.iter().collect());
        let called = self.placement.fronted(on);
        let recorded = self.state.services.proxy(on).into_iter().flat_map(|proxy| proxy.member.fronts.keys()).filter(|_| called == former);
        let fronted = called.union(&former).copied().chain(recorded).cloned().collect();
        let (services, refused) = Services::resolve((project, Some(on)), &host.target.instances, (&self.named.postgres, archiving), self.bound, schemas, memory, includes);
        (services.fronting(fronted), refused)
    }

    pub(super) fn services(&self, host: &'run Host<'run>) -> (Services<'run>, Vec<(Address, DeploymentError)>) { self.resolved(host, &self.deployment.artifacts.schemas, |owner| self.includes(owner)) }

    pub(super) async fn serve(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let replicated = self.placement.resources.instances.iter().filter(|instance| self.state.is_replicated(instance)).map(Instance::address).collect::<BTreeSet<_>>();
        let (services, refused) = self.services(host);
        let services = services.select(|address| !replicated.contains(address));
        refused.into_iter().filter(|(owner, _)| owner.kind() == Kind::Instance && !replicated.contains(owner)).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let blocked = unmounted(step, &self.placement.dependencies);
        let prepare = async |taken: &BTreeSet<_>, owners: Option<&BTreeSet<Address>>| {
            let operations = self.drawn(host, &services, taken, (owners, &blocked), self.kept_units()).await?;
            let operations = Operations { plan: operations.plan.without_removals(), ..operations };
            Ok(operations.of(|owner| self.includes(owner) && !blocked.contains(owner))?)
        };
        let docker = &host.ready()?.docker;
        let state = self.claim.state();
        let guarded = host.target.instances.iter().filter(|instance| instance.hosting == ServiceEngine::Postgres && state.replication(instance.name()).is_none());
        let guarded = guarded.map(Instance::address).filter(|address| !replicated.contains(address)).collect();
        let starting =
            self.claim.replicating(&guarded, async |replicating| start(docker, &self.operator.project, self.bound, &services.reserved_ports(), prepare, (self.claim, Some(replicating)), step).await);
        starting.await.and(stamp(self.claim, docker, Some(name)).await)?;
        self.lead_callers(&host.machine.id).await?;
        let (state, project, archiving) = (self.claim.state(), &self.operator.project, &self.deployment.artifacts.archiving);
        let archived =
            host.target.instances.iter().filter(|instance| ![&blocked, &replicated].iter().any(|others| others.contains(&instance.address())) && self.includes(&instance.address())).filter_map(
                |instance| {
                    let stored = state.services.member(instance.name(), Some(name)).ok()?;
                    Some((ServiceTarget { docker, project, stored, bound: self.bound }, archiving.get(instance.name())?))
                },
            );
        continuity::archiving::prepare(&self.operator, self.named, archived).await
    }

    async fn lead_callers(&self, on: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let _turn = self.fronts.lock().await;
        Box::pin(Entrances::new(&self.connections, self.claim).install_fronts(on)).await?;
        let (state, fronted) = (self.claim.state(), self.placement.fronted(on));
        let connectivity = self.connectivity_with(&state, |_| None);
        let leading = Box::pin(ingress::complete(self.run, &self.operator, Some(self.claim), &connectivity, |workload| fronted.contains(workload))).await;
        leading.unwrap_or_else(|error| tracing::warn!(machine = %on, error = %Report::new(error), "programs there do not reach every process they call yet"));
        Ok(())
    }

    pub(super) async fn copy_data(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let create = async |owners: &BTreeSet<Address>| {
            let schemas = self.deployment.artifacts.schemas.without_files();
            let hosts = self.hosts.values().filter(|host| host.target.instances.iter().flat_map(|instance| &instance.shares).any(|share| owners.contains(&share.owner)));
            let creating = hosts.map(async |host| {
                let (services, refused) = self.resolved(host, &schemas, |owner| owners.contains(owner));
                DeploymentError::all(refused.into_iter().filter(|(owner, _)| owners.contains(owner)).map(|(owner, error)| error.at(owner)))?;
                let exchange = self.exchange(host.target.instances.iter().map(Instance::name)).await;
                services.create(self.run, &self.operator, &exchange, &host.ready()?.docker, self.claim, owners).await
            });
            DeploymentError::all(join_all(creating).await.into_iter().filter_map(Result::err))
        };
        previews::fill((self.run, &self.operator, self.claim), self.review.original(), &self.placement.resources.instances, step, create).await
    }

    pub(super) async fn drawn(
        &self,
        host: &Host<'_>,
        services: &Services<'_>,
        taken: &BTreeSet<NonZero<u16>>,
        (owners, blocked): (Option<&BTreeSet<Address>>, &BTreeSet<Address>),
        kept: &BTreeSet<String>,
    ) -> Result<Operations, DeploymentError> {
        let (id, project) = (&host.machine.id, &self.operator.project);
        let Runtime { connection, docker, daemon, observed, .. } = host.ready()?;
        let observed = match owners {
            None => Cow::Borrowed(observed),
            Some(_) => Cow::Owned(docker.observe_project(project, self.bound).await?),
        };
        let serving = observed.containers.iter().filter(|held| kept.contains(held.name.as_str())).map(|held| held.id.clone()).collect();
        let policy = zirbana_docker::projects::plan::Policy { serving, keeps_undeclared: !self.is_complete(), .. };
        let state = self.claim.state();
        let (record, unavailable) = services.credentials(state.services.clone(), &state.volumes, &observed, Some((docker, &self.renames))).await;
        let (proxy, is_recovering) = (scheduling::proxy(id), matches!(self.review, crate::plan::Review::Recovery(_)));
        let is_drawn = |instance: &Name| {
            let address = services.address(instance);
            (!is_recovering || address == proxy)
                && self.deployment.basis.scope.writes(&address)
                && !blocked.contains(&address)
                && owners.is_none_or(|owners| owners.contains(&address))
                && unavailable.iter().all(|(owner, _)| *owner != address)
        };
        let connectivity = self.connectivity_with(&state, |_| None);
        let is_certified = |server: &Address| self.placement.instance(server).is_some_and(|instance| connectivity.certificate(instance, id).is_some());
        let wanted = services.ports(is_certified).filter(|(part, _)| is_drawn(part)).map(|(part, listening)| (part.clone(), listening));
        let assigned = assigned(connection, &record.ports(Some(id.name())), wanted, &published_ports(&observed.containers), taken).await?;
        let mut record = record.with_ports(Some(id), assigned);
        let declared = host.target.containers.as_slice();
        let placed = resources::replicas(&self.placement, Some(&state));
        let is_left = |replica: &Replica| {
            let is_unplaced = self.placement.refused.is_empty() && !placed.contains(replica);
            is_unplaced && replica.machine() == Some(id.name()) && self.claim.writes(&replica.owner) && state.services.server(&replica.owner).is_none()
        };
        let keeping = self.claim.update(|next| {
            next.forget_gone(&observed, is_left);
            services.names().filter(|part| is_drawn(part)).for_each(|part| record.instances.get_mut(part).into_iter().for_each(|drawn| next.services.take_member(part, Some(id), drawn)));
            Ok::<_, DeploymentError>(record)
        });
        let record = keeping.await?;
        let recorded = self.claim.state();
        let connectivity = self.connectivity_with(&recorded, |_| None);
        self.admit_connections(&connectivity).await?;
        configuration::open_firewall(self.claim, &connectivity, host.machine, host.reported()?).await?;
        let serving = state.backends().remove(&id.clone().into()).unwrap_or_default();
        let routed = Routed { placement: &self.placement, serving: &serving };
        let image = |image: &_| self.deployment.artifacts.images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into());
        let mounts = containers::mounts(Some(self.claim), &state.volumes, (docker, project, &observed), Some(id), declared, &image).await?;
        let environments = declared
            .iter()
            .filter(|container| !self.routes_container(&Address::from(&container.id)))
            .map(|container| self.values().container(container))
            .filter(|program| !program.is_deferred())
            .map(|program| (program.owner().clone(), program.resolve(&Unstarted).map_err(Arc::new)))
            .collect();
        let machine = ContainerHost {
            files: self.host,
            docker,
            daemon,
            machine: Some(id),
            declared,
            ingress: Some(routed),
            ports: BTreeMap::new(),
            private: Some(&connectivity),
            addresses: connectivity.addresses(id).into_iter().collect(),
            mounts,
            environments,
            lifetime: ServiceLifetime::Durable,
        };
        let operations = services.changes(&machine, &record, unavailable, (&observed, policy), image).await?;
        let operations = match self.review {
            crate::plan::Review::Recovery(_) => operations.of(|owner| owner.kind() == Kind::Container || *owner == proxy)?,
            _ => operations,
        };
        let recording = self.claim.update(|next| {
            operations.record(self.claim, Some(id), next);
            Ok::<_, DeploymentError>(())
        });
        recording.await.map(|()| operations)
    }

    async fn contents(&self, on: &Name, instance: &Instance<Hosting>, exchange: &MessageExchange, settled: Option<impl Fn(&Address, Result<(), DeploymentError>)>) -> Result<Filled, DeploymentError> {
        let host = self.host(on)?;
        let (services, refused) = self.services(host);
        let failed = refused.into_iter().filter(|(owner, _)| instance.shares.iter().any(|share| share.owner == *owner));
        match &settled {
            Some(settled) => failed.for_each(|(owner, error)| settled(&owner, Err(error))),
            None => DeploymentError::all(failed.map(|(_, error)| error))?,
        }
        let retires = settled.is_none();
        services.reconcile((self.run, &self.operator, exchange), &host.ready()?.docker, self.claim, (instance.name(), retires), settled).await
    }

    // --- [DATABASES]

    pub(super) fn apart_from_writer(&self, address: &Address) -> Option<&Id<{ Kind::Machine }>> {
        let (state, instance) = (self.claim.state(), self.placement.instance(address)?);
        let writer = state.writer_of(instance)?;
        self.review.machine().map(|cut| cut.machine).filter(|machine| *machine != writer)
    }

    pub(super) async fn database(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let name = instance.name();
        let left = |leaves: bool| self.leaving.lock().extend(leaves.then(|| address.clone()));
        let state = self.claim.with_current_writers().await?;
        if let Some(on) = state.writer_of(instance) {
            if matches!(self.review, crate::plan::Review::Recovery(_)) {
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
                let Filled { leaves_databases, changes } = self.contents(on.name(), instance, &exchange, Some(settle)).await?;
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
        let shut_out = change.configuration.machines(self.named).filter(|machine| state.availability(machine).retains_work() && !state.admits(self.named, &runtime, &(&machine.id).into()));
        let admitting = stream::iter(shut_out).then(async |machine| Arrival::new(&self.operator, self.claim, machine)?.admit(&change.configuration, &state).await);
        if let Vacancy::Waiting { reason } = step.bounded(Box::pin(admitting.try_collect::<Vec<_>>())).await??.into_iter().collect() {
            return Err(refused(address, reason));
        }
        let taken = Identities::of(self.state, step).object(&runtime).cloned();
        let exchange = self.exchange([name]).await;
        let Shared { databases, reconciled: Reconciled { leaves_databases, failures, .. } } =
            Box::pin(share((change, taken), instance, &self.operator, (self.claim, &exchange), &|owner| self.includes(owner), false, (self.bound, step))).await?;
        databases.into_iter().for_each(|(owner, result)| settle_share(step, &exchange, &owner, result));
        DeploymentError::all(failures).map(|()| left(leaves_databases))
    }

    pub(super) async fn release_shares(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let state = self.claim.with_current_writers().await?;
        let (unclaimed, leaves) = (unclaimed(instance, &state), self.leaving.lock().contains(&instance.address()));
        let passes = state.services.is_passing(instance);
        match (state.writer_of(instance), self.inventory.managed.get(instance.name())) {
            _ if unclaimed.is_empty() && !leaves && !passes => return Ok(()),
            _ if self.apart_from_writer(address).is_some() => return Ok(()),
            (Some(on), _) => {
                let exchange = self.exchange([instance.name()]).await;
                let Filled { changes, .. } = step.bounded(Box::pin(self.contents(on.name(), instance, &exchange, None::<fn(&Address, Result<(), DeploymentError>)>))).await??;
                step.bounded(self.follow(instance, changes)).await??;
                let host = self.host(on.name())?;
                step.bounded(Box::pin(self.services(host).0.end_former_logins((&self.operator, &host.ready()?.docker), self.claim, instance.name()))).await??;
            }
            (None, Some(change)) if change.status.object().is_some() => {
                let exchange = self.exchange([instance.name()]).await;
                let Shared { reconciled: Reconciled { failures, .. }, .. } =
                    Box::pin(share((change, None), instance, &self.operator, (self.claim, &exchange), &|owner| self.includes(owner), true, (self.bound, step))).await?;
                DeploymentError::all(failures)?;
                let ended = state.unheld_logins(instance.name());
                if !ended.is_empty() {
                    let ending = async |server: Administration<'_>| crate::rotation::end_former_logins(&server, (instance, &exchange), &state, &ended).await;
                    Box::pin(self.operator.administer(self.run, self.claim.into(), instance.name(), ending)).await?;
                    self.claim.end_former_logins(instance.name(), &ended).await?;
                }
            }
            (None, _) => return Ok(()),
        }
        if unclaimed.is_empty() {
            return Ok(());
        }
        let revoked = self.claim.update(|next| {
            let server = next.services.instances.get_mut(instance.name()).ok_or_else(|| PlanError::unrecorded(instance.name()))?;
            server.credentials.revoked.extend(unclaimed);
            Ok::<_, DeploymentError>(())
        });
        revoked.await
    }

    // --- [SUPERVISION]

    fn selects_daemon(&self, address: &Address) -> bool { self.readiness(address) == Readiness::Ready }

    async fn relay(&self, host: RelayHost<'_>, machine: &zirbana_machine::Machine) -> Result<Option<Relay>, DeploymentError> {
        let (relay, given) = host.selected(machine).await?;
        self.record_paths(&host.caller(), &host.machine.into(), &given).await?;
        Ok(relay)
    }

    pub(super) async fn supervise(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (id, runtime, state, target) = (&host.machine.id, host.ready()?, self.claim.state(), self.named.id.name());
        let machine = zirbana_machine::Machine::from(runtime.connection.clone());
        let Destination { home, architecture } = match &runtime.installed {
            Some((destination, _)) => destination.clone(),
            None => Destination::read(&machine, name).await?,
        };
        let units = ProjectServices::new(manager(machine, &home), &self.operator.project, Some(target), Some(id), self.bound);

        // --- [DECLARED]

        let exchange = self.exchange(host.target.instances.iter().map(Instance::name)).await;
        let assigned = HostDuties {
            operator: &self.operator,
            environment: self.named,
            placement: &self.placement,
            state: &state,
            machine: id,
            entrances: &self.entrances,
            instances: &host.target.instances,
            serves: self.serves(&self.placement, name),
        };
        let connectivity = self.connectivity_with(&state, |_| None);
        let relaying = assigned.serves.then(|| self.relay(RelayHost { exchange: &exchange, connectivity: &connectivity, machine: id }, &units.manager.machine));
        let relay = OptionFuture::from(relaying).await.unwrap_or(Ok(None));
        let selects = |owner: &Address| self.selects_daemon(owner);
        let (folders, selected) = (Manager::Systemd.default_path(), related(&self.placement.resources.daemons, id, selects));
        let locating = located(&units.manager.machine, folders.as_ref(), selected, self.bound);
        let (mut duties, programs) = tokio::join!(Box::pin(assigned.read(relay, &units.manager, &architecture)), locating);
        let ((here, failures), unlocated) = parted(programs.map(|located| (located.daemons, located.failures)));
        let (declared, unfilled) = units.configured(&here, &self.host.root, self.values(), |owner| selects(owner) && !failures.contains_key(owner));
        let blocked = failures.into_iter().filter(|(owner, _)| selects(owner)).chain(unfilled).map(|(owner, error)| {
            step.settle_part(&owner, Err(error));
            owner
        });
        let blocked = blocked.collect::<BTreeSet<_>>();
        let deferred = here.iter().filter(|daemon| self.values().is_bound(daemon)).map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        step.admit().await?;

        // --- [OBSERVERS]

        let complete = self.is_complete();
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
        let observed = self.inventory.units.get(name).filter(|_| host.standing.is_some_and(|planned| planned.current(self.claim.lease()).is_some()));
        let supervised = units.reconcile(&services, &is_included, observed).await;
        if supervised.is_ok() {
            let included = services.iter().filter_map(|service| units.daemon_id(&service.id.name).and_then(|id| is_included(&id).then_some((id, service))));
            included.for_each(|(id, service)| match here.iter().find(|daemon| daemon.id == id) {
                Some(daemon) => {
                    let address = Address::from(&id);
                    step.settle_part(&address, units.daemon(service, daemon, state.secrets::<work::machines::Daemon>(&address)));
                }
                None => step.settle_part(&changes::machine_address(name, Some(Segment::Daemon(id.name().clone()))), units.duty(service)),
            });
        }
        let unread = duties.into_values().filter_map(Result::err);
        DeploymentError::all(unlocated.into_iter().chain(supervised.err()).chain(unread))
    }

    pub(super) async fn bound_daemon(&self, owner: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let daemon = self.placement.resources.daemons.iter().find(|daemon| Address::from(&daemon.id) == *owner).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let host = self.host(daemon.on.name())?;
        let runtime = host.ready()?;
        let machine = zirbana_machine::Machine::from(runtime.connection.clone());
        let (home, target) = (Destination::read(&machine, host.machine.id.name()).await?.home, self.named.id.name());
        let here = related(&self.placement.resources.daemons, &daemon.on, |address| address == owner);
        let located = located(&machine, Manager::Systemd.default_path().as_ref(), here, self.bound).await?.complete()?;
        let trust = trust(EngineHome::new(daemon.scope, &home), &self.operator.project);
        let applied = self.environment(host, &self.values().daemon(daemon), Some(trust)).await?;
        let units = ProjectServices::new(manager(machine, &home), &self.operator.project, Some(target), Some(&daemon.on), self.bound);
        let services = located.iter().map(|held| service(&units.prefix, held, &home, &self.host.root)).collect();
        step.admit().await?;
        units.bind(services, daemon, applied, self.claim.state().secrets::<work::machines::Daemon>(owner)).await
    }

    // --- [CONTAINERS]

    pub(super) async fn bound_container(&self, owner: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let container = self.placement.resources.containers.iter().find(|container| Address::from(&container.id) == *owner).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let host = self.host(container.on.name())?;
        let (id, project, state, runtime) = (&host.machine.id, &self.operator.project, self.claim.state(), host.ready()?);
        let Runtime { docker, daemon, .. } = runtime;
        let observed = docker.observe_project(project, self.bound).await?;
        let image = |image: &_| self.deployment.artifacts.images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into());
        let environment = self.environment(host, &self.values().container(container), None).await?;
        let declared = [Container { on: (), ..container.clone() }];
        let mounts = containers::mounts(Some(self.claim), &state.volumes, (docker, project, &observed), Some(id), &declared, &image).await?;
        let serving = state.backends().remove(&id.clone().into()).unwrap_or_default();
        let policy = zirbana_docker::projects::plan::Policy { serving: serving.clone(), ready: serving.clone(), .. };
        let routed = Routed { placement: &self.placement, serving: &serving };
        let environments = BTreeMap::from([(owner.clone(), Ok(environment))]);
        let addresses = self.connectivity_with(&state, |_| None).addresses(id).into_iter().collect();
        let target = ContainerHost {
            files: self.host,
            docker,
            daemon,
            machine: Some(id),
            declared: &declared,
            ingress: Some(routed),
            ports: BTreeMap::new(),
            private: None,
            addresses,
            mounts,
            environments,
            lifetime: ServiceLifetime::Durable,
        };
        let withdraw = async |leaving: &[zirbana_docker::containers::Container]| self.withdraw_container(owner, docker, leaving).await;
        step.admit().await?;
        let applied = containers::apply_bound(project, &target, owner, self.bound, (&observed, policy), image, withdraw).await;
        let stamped = stamp(self.claim, docker, Some(id.name())).await;
        both(applied, stamped).map(|(outputs, ())| outputs)
    }

    pub(super) async fn finish_containers(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let docker = &host.ready()?.docker;
        let finishing = async {
            let observed = docker.observe_project(project, self.bound).await?;
            let (replacing, declared) = (observed.replacing(), host.target.containers.iter().map(|container| project.container_name(container.id.name())).collect::<BTreeSet<_>>());
            let replaced = observed.containers.iter().filter(|held| replacing.contains(held.name.as_str()) && declared.contains(&held.name));
            let workloads = host.target.containers.iter().map(|container| Address::from(&container.id)).filter(|owner| self.state.publication(owner).is_some() || self.placement.is_routed(owner));
            self.settle_routes(&workloads.collect()).await?;
            let settled = join_all(replaced.map(async |held| docker.settle(project, &held.id, Handover::Complete).await)).await;
            DeploymentError::all(settled.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
            if !self.unclaimed(name).is_empty() {
                let kept = self.units_beside(&self.read_exchange().await.awaited()).into_iter().chain(self.claim.state().router_units(project)).collect();
                let empty = BTreeSet::new();
                let operations = self.drawn(host, &self.services(host).0, &BTreeSet::new(), (Some(&empty), &empty), &kept).await?;
                docker.apply_plan(operations.plan.removals(), self.bound).await?;
            }
            Ok(Outputs::default())
        };
        step.bounded(Box::pin(finishing)).await?
    }

    pub(super) async fn discard(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = retention::Host { docker: &self.host(name)?.ready()?.docker, project: &self.operator.project, machine: name, bound: self.bound };
        let current = self.apps.values().filter_map(|app| app.image(name)).cloned();
        let jobs = Box::pin(open_jobs(self.run, &self.operator, (&self.claim.state(), self.claim.into()))).await;
        host.discard((&self.claim.state(), &jobs), |app| self.includes(app), |app| self.current(app), (current, self.is_whole())).await
    }
}

fn settle_share(step: &Step<'_, Infrastructure, DeploymentError>, exchange: &MessageExchange, owner: &Address, result: Result<(), DeploymentError>) {
    if result.is_err() || !exchange.moves(owner) {
        settle(step, owner, result);
    }
}

fn parted<Read: Default>(read: Result<Read, DeploymentError>) -> (Read, Option<DeploymentError>) { read.map_or_else(|error| (Read::default(), Some(error)), |held| (held, None)) }
