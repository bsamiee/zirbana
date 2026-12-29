use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerSummary, DeviceRequest};
use futures::future::{OptionFuture, join_all};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use secrecy::SecretString;
use tokio::sync::{OnceCell, Semaphore};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::container::{Container, Lifetime, Run};
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, BACKUP_SANITIZED, COLLECTOR, LIVENESS, MONITOR, OUTBOX_RELAY, Readiness};
use zirbana::machine::Machine;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, RecordedAddress, Segment};
use zirbana::resource::connection::Property;
use zirbana::{names::Key, names::Name, quantities::Size};
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::{lasting, published};
use zirbana_docker::{Docker, DockerError, projects::Observation, projects::replacement::Handover};
use zirbana_machine::firewall::{self, Policy};
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_placement::{PlanError, errors::PlacementConflict};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::Manager;
use zirbana_service_manager::supervision::Scope;
use zirbana_ssh::{SshError, forwarding::Forward};

use super::Deploying;
use super::releases::outlast;
use crate::accounts::suppliers::Identities;
use crate::application::image::discard_unneeded;
use crate::application::task::await_data;
use crate::application::{application, launching};
use crate::changes::{self, operation_timeout};
use crate::containers::{self, ContainerHost, Routed};
use crate::continuity::data::Captured;
use crate::continuity::{copies, data, sanitized};
use crate::definition::values::{Inputs, Program, Suppliers, Unstarted, Values};
use crate::errors::{both, refused};
use crate::grants::imports::Imports;
use crate::host::ownership::owner;
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{Destination, install};
use crate::machines::daemons::{configured, located, manager, related, service, service_prefix, supervise, supervise_bound, trust};
use crate::machines::storage::{self, reserved};
use crate::machines::{allow_registries, configuration, prepare_docker, registries, servers};
use crate::network::connectivity::{Connections, Connectivity, Paths, openings};
use crate::network::ingress::{self, Exposure, retained_backends};
use crate::observation::collection::{self, Collector};
use crate::observation::monitoring;
use crate::plan::graph::Planning;
use crate::plan::inventory::ssh::{self, GpuWorkloads};
use crate::plan::inventory::{Provision, Reached, demand};
use crate::plan::resources;
use crate::plan::{Deployment, Original};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::hosted::{Shared, share, unclaimed};
use crate::services::ports::{Operations, settle, start, unmounted};
use crate::services::postgres::Reconciled;
use crate::state::Claim;
use crate::state::copies::{CopiedResource, DataCopy, PublishedCopy};
use crate::state::record::{Replica, assign_ports, stamp};
use crate::state::release::{Running, kept};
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
    facts: Option<&'run ssh::Observation>,
    login: OnceCell<zirbana_ssh::Client>,
}

pub(super) struct Runtime {
    pub connection: zirbana_ssh::Client,
    pub docker: Docker,
    pub recovery: Docker,
    pub daemon: zirbana_docker::Daemon,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub builds: Semaphore,
    pub settled: Observation,
    firewall: Option<Policy>,
    facts: ssh::Observation,
    memory: BTreeMap<Address, Size>,
    installed: Option<(Destination, String)>,
    observed: Observation,
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, deployment: &'run Deployment<'run>, planning: &Planning<'run>) -> Self {
        let assignment = &deployment.assignment;
        let resources = &assignment.placement.resources;
        let instances = resources.instances.iter().filter(|instance| !deployment.leaves_out(&instance.address())).filter_map(|instance| match &instance.placed.hosting {
            Hosting::Machine { engine, on } if *on == machine.id => Some(Instance { placed: *engine, ..instance.clone() }),
            _ => None,
        });
        let is_accepted = |id: Address| !deployment.leaves_out(&id) && planning.includes(&id) && planning.waits_for(&id).is_none();
        let containers = resources.containers.iter().filter(|container| container.on == machine.id && is_accepted((&container.id).into()));
        let target = Target { instances: instances.collect(), containers: containers.map(|container| Container { on: (), ..container.clone() }).collect() };
        let (name, observed) = (machine.id.name(), &planning.inventory.machines);
        let is_reconnecting = planning.way(name).filter_map(|step| observed.get(step)?.provision).any(Provision::is_reconnecting);
        let (runtime, login) = Default::default();
        Self { machine, target, runtime, standing: assignment.machines.get(name).filter(|_| !is_reconnecting), facts: observed.get(name).and_then(|held| held.host.as_ref()), login }
    }

    pub(super) fn facts(&self) -> Option<&ssh::Observation> { self.runtime.get().map(|runtime| &runtime.facts).or(self.facts) }

    pub(super) fn ready(&self) -> Result<&Runtime, DeploymentError> { self.runtime.get().ok_or_else(|| servers::unsupported(self.machine, "the host is not prepared")) }
}

pub(super) struct Connected<'connected, 'run> {
    pub deploying: &'connected Deploying<'run>,
    pub connections: &'connected Connections<'connected, 'connected>,
    pub imports: &'connected Imports,
}

impl Suppliers for Connected<'_, '_> {
    fn connection(&self, app: &App, key: &Key, property: Property) -> Result<Option<SecretString>, DeploymentError> { self.connections.field(app, key, property) }

    fn granted(&self, contract: &RecordedAddress, property: Property) -> Result<Option<SecretString>, DeploymentError> { self.imports.field(contract, property) }

    fn machine(&self, machine: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> { self.deploying.address(machine) }

    fn workload(&self, workload: &Address, property: Property) -> Result<String, DeploymentError> { self.connections.workload(self.deploying.values().view(), workload, property) }

    fn authorities(&self) -> BTreeMap<String, String> { self.connections.authorities() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planning<'_> {
    pub(crate) fn needed_units(&self, machine: &Name) -> BTreeSet<String> {
        let on = |held: &Id<{ Kind::Machine }>| held.name() == machine;
        let instances = self.placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(on)).map(|instance| instance.address().child(Segment::Runtime));
        let containers = self.placement.resources.containers.iter().filter(|container| on(&container.on)).map(|container| Address::from(&container.id));
        instances.chain(containers).flat_map(|address| self.placed(&address)).map(|(_, unit)| unit).chain(self.kept_units().iter().cloned()).collect()
    }
}

impl<'run> Deploying<'run> {
    pub(super) fn host(&self, name: &Name) -> Result<&'run Host<'run>, DeploymentError> { self.hosts.get(name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() }) }

    fn address(&self, machine: &Id<{ Kind::Machine }>) -> Result<String, DeploymentError> {
        let host = self.host(machine.name())?;
        let address = host.runtime.get().map(|runtime| runtime.connection.host().to_owned()).or_else(|| Reached::host(host.machine, host.standing));
        address.map_or_else(|| Unstarted.machine(machine), Ok)
    }

    pub(super) fn values(&self) -> Values<'_> { Values { document: self.operator.document, environment: Some(self.named), secrets: &self.operator.held.names } }

    async fn environment(&self, host: &Host<'_>, program: &Program<'_>, trust: Option<String>) -> Result<Inputs, DeploymentError> {
        let (connectivity, state, hosted) = (self.connectivity()?, self.claim.state(), self.hosted());
        let target = (&host.machine.id, &host.ready()?.docker, &self.operator.project);
        let connections = connectivity.values(target, (self.values().view(), &self.placement), (&state.services, &hosted), program.connections(), trust).await?;
        let imports = self.imports(host, &program.owner().root().clone().into(), &connections).await?;
        program.resolve(&Connected { deploying: self, connections: &connections, imports: &imports })
    }

    // --- [CONNECTIONS]

    pub(super) async fn login(&self, host: &'run Host<'run>, step: &Step<'_, Address, DeploymentError>) -> Result<&'run zirbana_ssh::Client, DeploymentError> {
        let opened = host.login.get_or_try_init(async || match host.standing {
            Some(planned) => Ok(planned.connection.clone()),
            None => Box::pin(servers::first_login(&self.connections, host.machine, Identities::of(self.state, step))).await,
        });
        opened.await
    }

    fn observations(&self) -> impl Iterator<Item = (&Name, &ssh::Observation, Option<&Observation>)> {
        self.hosts.iter().filter(|(name, host)| host.runtime.initialized() || self.is_known(name)).filter_map(|(&name, host)| {
            let observed = host.runtime.get().map(|runtime| &runtime.observed);
            Some((name, host.facts()?, observed))
        })
    }

    pub(super) fn paths<T>(&self, read: impl FnOnce(&Paths<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (evidence, _) = demand::evidence(&self.operator.project, self.observations(), &self.inventory.peers, Some(self.state));
        let routes = self.placement.admit(self.operator.document, self.named, &evidence).paths;
        let addresses = evidence.addresses.into_iter().filter_map(|(name, addresses)| Some((*self.hosts.get_key_value(&name)?.0, addresses))).collect();
        read(&Paths { environment: self.named, placement: &self.placement, routes: &routes, addresses })
    }

    pub(super) async fn exposure(&self, host: &Host<'_>) -> Result<Exposure, DeploymentError> {
        let (id, state) = (&host.machine.id, self.claim.state());
        let server = self.connections.server(host.machine, (&*state).into()).await?;
        let reserved = reserved(self.named, id).map(|address| Ok(storage::details(&state, &address)?.and_then(|details| details.ip()))).collect::<Result<_, DeploymentError>>()?;
        let supplied = (server.as_ref(), host.ready()?.connection.host());
        let exposure = host.facts().and_then(|facts| demand::exposure((self.named, &self.placement), id, (facts, &self.inventory.peers), supplied, reserved));
        exposure.ok_or_else(|| servers::unsupported(host.machine, "did not report the addresses its routes would answer on"))
    }

    pub(super) fn connectivity(&self) -> Result<Connectivity, DeploymentError> { self.paths(|paths| Ok(Connectivity::observe(paths, &self.inventory.consumers))) }

    pub(super) async fn settle_firewall(&self, host: &Host<'_>, runtime: &Runtime) -> Result<(), DeploymentError> {
        let machine = host.machine;
        let address = changes::machine_address(machine.id.name(), Some(Segment::Runtime));
        let prior = configuration::managed(self.state, machine.id.name())?;
        let change = match &runtime.firewall {
            Some(policy) => firewall::Change::Set(policy),
            None if !machine.upkeep.firewall && prior.tracks_firewall() => firewall::Change::Remove,
            None => return Ok(()),
        };
        self.claim.admit().await?;
        let applied = firewall::reconcile(&runtime.connection.clone().into(), owner(&self.operator.project), change, operation_timeout(&address)).await?;
        if prior.applied.as_ref() == Some(&applied) && !machine.upkeep.firewall {
            return Ok(());
        }
        let policies = serde_json::to_value(applied)?;
        let recording = self.claim.record(&address, |record| {
            let outputs = record.outputs_mut().ok_or_else(|| servers::unsupported(machine, "has no completed preparation for its firewall"))?;
            Ok::<_, DeploymentError>(outputs.values.insert(configuration::FIREWALL.to_owned(), policies))
        });
        recording.await?.map(drop)
    }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let id = &host.machine.id;
        let within = operation_timeout(&step.change.address);
        let connection = servers::initialized(host.machine, self.login(host, step).await?.clone(), self.state, within).await?;
        self.connections.enroll(self.claim, host.machine, self.state, &connection).await?;
        storage::attachments::clean_departed(self.named, self.state, id, &connection.clone().into()).await?;
        let workloads = GpuWorkloads::from_runs(project, self.placement.runs_on(id));
        let connection = match host.standing {
            Some(planned) if !planned.connection.is_closed() && planned.engine.is_some() => connection,
            _ => prepare_docker(connection, within / 2).await?,
        };
        let declared = registries(self.operator.document);
        let (facts, runtime) = Box::pin(ssh::observe(&connection, project, &workloads, &declared, self.bound)).await?;
        let (docker, daemon, observed) = runtime.ok_or_else(|| servers::unsupported(host.machine, "Docker stopped answering during preparation"))?;
        let engine = daemon.info.id.as_deref().filter(|value| !value.is_empty());
        if step.request.work.get("engine").and_then(serde_json::Value::as_str).is_some_and(|planned| Some(planned) != engine) {
            return Err(servers::unsupported(host.machine, "the Docker engine changed after planning"));
        }
        let memory = self.admit(name, &facts)?;
        allow_registries(&connection, &declared).await?;
        let upkeep = &host.machine.upkeep;
        let placing = (step.change.recorded && step.request.work.get("upkeep").is_some()).then(async || {
            step.admit().await?;
            configuration::place(&connection, upkeep, project, within).await
        });
        OptionFuture::from(placing).await.transpose()?;
        let machine = zirbana_machine::Machine::from(connection.clone());
        let opening = (step.change.recorded && upkeep.firewall).then(async || {
            let state = self.claim.state();
            let granted = openings(&self.placement, id, &self.inventory.consumers, &state.services);
            let policy = configuration::policy(self.named, host.machine, &self.placement.routes, granted, (connection.port(), Some(&facts), self.inventory))
                .ok_or_else(|| servers::unsupported(host.machine, "could not read host addresses for its firewall"))?;
            step.admit().await?;
            let applied = firewall::reconcile(&machine, owner(project), firewall::Change::Open(&policy), within).await?;
            Ok::<_, DeploymentError>(((applied.len() > 1).then_some(policy), serde_json::to_value(applied)?))
        });
        let engine = engine.map(|identity| ("engine".to_owned(), identity.into()));
        let (firewall, policies) = match OptionFuture::from(opening).await.transpose()? {
            Some((pending, policies)) => (pending, Some(policies)),
            None => (None, step.current().and_then(|outputs| outputs.values.get(configuration::FIREWALL)).cloned()),
        };
        let values = engine.into_iter().chain(policies.map(|policies| (configuration::FIREWALL.to_owned(), policies))).collect();
        let outputs = Outputs { values, ..Outputs::default() };
        OptionFuture::from(collection::requested(self.named).then(|| collection::persistent_journal(&machine))).await.transpose()?;
        let recovery = self.claim.fenced(Docker::connect(docker.host().clone())?).with_request_timeout(Ready::within().into());
        let docker = self.claim.fenced(docker);
        for (address, publication, restored) in self.restoring_routes.iter().filter(|(_, publication, _)| publication.gateway == *id || publication.backends.contains_key(name)) {
            restored
                .get_or_try_init(async || {
                    let gateway = (publication.gateway != *id).then(async || self.connections.docker(self.host(publication.gateway.name())?.machine, &self.claim.state()).await);
                    let proxy = OptionFuture::from(gateway).await.transpose()?.map_or_else(|| docker.clone(), |remote| self.claim.fenced(remote));
                    publication.restore(&proxy, project).await.map_err(|error| error.at(address.clone()))?;
                    self.claim.record(address, |held| held.reject(format!("release {} replaced it", self.release.revision))).await?;
                    Ok::<_, DeploymentError>(())
                })
                .await?;
        }
        let accelerators = facts.accelerators.as_ref().and_then(|devices| devices.as_ref().ok());
        let devices = accelerators.map(|held| workloads.claim(name, &held.inventory)).transpose()?.unwrap_or_default();
        let state = self.claim.state();
        let serves = self.serves(&self.placement, name)
            && (host.target.instances.iter().any(|instance| crate::services::postgres::queues::relays::uses_messaging(instance, &state.services))
                || continuity::schedule::requires_writer(self.named, &host.target.instances, continuity::schedule::volumes(&self.placement, id))
                || continuity::schedule::requires_pruning(self.named, id));
        let is_supervised = serves
            || collection::requested(self.named)
            || ingress::liveness::required(&self.placement, id)
            || monitoring::needed(self.named, id, self.gateway.as_ref())
            || self.placement.runs_on(id).any(|(run, _)| run.trigger.is_deferred() && self.includes(&(&run.process.app).into()))
            || host.target.containers.iter().any(|unit| unit.run == Run::Manual || matches!(unit.lifetime, Lifetime::Expiring { .. }));
        let daemons = self.placement.resources.daemons.iter().filter(|unit| unit.on == *id && self.selects_daemon(&(&unit.id).into()));
        let probed = daemons.filter(|unit| matches!(unit.keep.ready, Some(Readiness::Probe(_)))).map(|unit| unit.scope);
        let scopes = probed.chain(is_supervised.then_some(Scope::System)).collect::<BTreeSet<_>>();
        let installing = OptionFuture::from((!scopes.is_empty()).then(async || {
            let destination = Destination::read(&machine, name).await?;
            let release = self.host.engine.release(&machine, name, &destination.architecture).await?;
            step.admit().await?;
            install(&manager(machine, &destination.home), &release, &scopes).await?;
            Ok::<_, DeploymentError>((destination, release.version))
        }));
        let settling = async {
            let (is_replacing, bridge) = (!observed.replacing(project).is_empty(), project.network());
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
        let (current, installed) = both(joined, placed.transpose())?;
        let ready = kept(&state)?.iter().flat_map(|running| running.on(name)).map(str::to_owned).collect();
        let released = state.releasing().filter(|request| request.outcome.is_some()).filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
        let serving = released.iter().flat_map(|running| running.on(name)).map(str::to_owned).chain(retained_backends(&state)?.remove(name).unwrap_or_default()).collect();
        let settled = Observation { ready, ..launching(current.clone(), serving) };
        let builds = Semaphore::new(daemon.info.ncpu.and_then(|count| usize::try_from(count).ok()).unwrap_or(1).max(1));
        drop(host.runtime.set(Runtime { connection, docker, recovery, daemon, devices, builds, settled, firewall, facts, memory, installed, observed: current }));
        Ok(outputs)
    }

    fn admit(&self, name: &Name, facts: &ssh::Observation) -> Result<BTreeMap<Address, Size>, DeploymentError> {
        let hosts = self.observations().filter(|(known, ..)| *known != name).chain([(name, facts, None)]);
        let (evidence, _) = demand::evidence(&self.operator.project, hosts, &self.inventory.peers, Some(self.state));
        let pending = |peer: &Id<{ Kind::Machine }>| !evidence.machines.contains_key(peer.name());
        let concerns = |conflict: &PlacementConflict| match conflict {
            PlacementConflict::Count { workload, .. } => self.placement.allocations().any(|held| held.machine.name() == name && held.workload == workload),
            PlacementConflict::Unreachable { machine, .. } if machine == name =>
                !self.placement.paths.iter().any(|(source, target, _)| source.name() == name && pending(target) || target.name() == name && pending(source)),
            _ => conflict.machine() == Some(name),
        };
        let admission = self.placement.admit(self.operator.document, self.named, &evidence);
        match admission.result {
            Err(PlanError::Conflicts(conflicts)) => NEVec::try_from_vec(conflicts.into_iter().filter(concerns).collect()).map_or(Ok(()), |held| Err(PlanError::Conflicts(held))),
            result => result,
        }?;
        Ok(admission.memory)
    }

    // --- [FILESYSTEMS]

    pub(super) async fn mount_disk(&self, name: &Name, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let state = &self.claim.state();
        let address = Address::from(Segment::Disk(name.clone()));
        let disk = self.named.disks.iter().find(|disk| disk.id.name() == name).ok_or_else(|| refused(&address, "the disk is not declared"))?;
        let host = self.host(disk.on.name())?.ready()?.connection.clone().into();
        let asset = storage::AssetWork::open(&address, self.named, &self.operator.accounts, Identities::of(state, step)).await?;
        let guest = step.bounded(asset.guest_disk()).await??;
        guest.prepare(&host, (&self.operator.document.backend, self.named.id.name()), state, step).await
    }

    // --- [SERVICES]

    pub(super) async fn volume(&self, name: &Name, request: uuid::Uuid) -> Result<(), DeploymentError> {
        let volume = self.placement.resources.volumes.iter().find(|volume| volume.id.name() == name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
        let runtime = self.host(volume.on.name())?.ready()?;
        let machine = zirbana_machine::Machine::from(runtime.connection.clone());
        let host = containers::volumes::Host { name: Some(volume.on.name()), machine: &machine, home: EngineHome::System };
        containers::volumes::ensure(self.claim, &self.operator.project, &runtime.docker, &runtime.observed, volume, host, request).await
    }

    fn resolved(&self, host: &'run Host<'run>) -> (Services<'run>, Vec<(Address, DeploymentError)>) {
        let memory = |instance: &Instance| host.runtime.get()?.memory.get(&instance.address()).copied();
        Services::resolve(&self.operator.project, &host.target.instances, &self.named.postgres, self.bound, &self.deployment.artifacts.schemas, memory, |owner| self.includes(owner))
    }

    pub(super) async fn serve(&self, name: &Name, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (services, refused) = self.resolved(host);
        refused.into_iter().filter(|(owner, _)| owner.kind() == Kind::Instance).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let connectivity = self.connectivity()?;
        let blocked = unmounted(step, &self.placement.dependencies);
        let prepare = async |taken: &BTreeSet<_>, owners: Option<&BTreeSet<Address>>| {
            let operations = self.drawn(host, &services, &connectivity, taken, (owners, &blocked), self.kept_units()).await?;
            let operations = Operations { plan: operations.plan.without_removals(), ..operations };
            Ok(operations.of(|owner| self.includes(owner) && !blocked.contains(owner))?)
        };
        let docker = &host.ready()?.docker;
        let started = start(docker, &self.operator.project, self.bound, &services.reserved_ports(), prepare, self.claim, step).await;
        started.and(stamp(self.claim, docker, Some(name)).await)
    }

    pub(super) async fn copy_data(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        copies::settle(self.run, &self.operator, self.claim).await?;
        let awaited = self.claim.state().awaited().clone();
        if awaited.is_empty() {
            return Ok(());
        }
        let original = self.review.original().ok_or(DeploymentError::Unresolved("environment whose data this preview starts from"))?;
        step.admit().await?;
        self.create_tenants(&awaited).await?;
        let archives = sanitized::newest(self.run, original.document, original.environment, self.operator.host, &awaited).await?;
        await_data(self.operator.document, self.claim, archives.iter().map(|(owner, ..)| owner.clone()).collect()).await?;
        let resources = archives.iter().map(|(owner, archive, Captured { at, .. })| (owner.clone(), original.copied(*archive, *at))).collect();
        let published = PublishedCopy { resources, schedules: original.schedules.then(Timestamp::now), expires: None };
        let mut declared = data::resources(self.operator.document, &self.placement.resources.instances, []);
        let copied = archives.into_iter().filter_map(|(owner, _, captured)| Some((declared.remove(&owner)?, captured))).collect();
        step.admit().await?;
        Box::pin(copies::load(self.run, &self.operator, self.claim, copied, published)).await.map(drop)
    }

    async fn create_tenants(&self, owners: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let schemas = self.deployment.artifacts.schemas.without_files();
        let serving = |host: &'run Host<'run>| host.target.instances.iter().filter(move |instance| instance.shares.iter().any(|share| owners.contains(&share.owner)));
        let creating = self.hosts.values().filter(|&host| serving(host).next().is_some()).map(async |host| {
            let runtime = host.ready()?;
            let memory = |instance: &Instance| runtime.memory.get(&instance.address()).copied();
            let (services, refused) = Services::resolve(&self.operator.project, &host.target.instances, &self.named.postgres, self.bound, &schemas, memory, |owner| owners.contains(owner));
            DeploymentError::all(refused.into_iter().filter(|(owner, _)| owners.contains(owner)).map(|(owner, error)| error.at(owner)))?;
            let unsettled = Mutex::new(Vec::new());
            let settled = |owner: &Address, result: Result<(), DeploymentError>| unsettled.lock().extend(result.err().map(|error| error.at(owner.clone())));
            let reconciling =
                serving(host).map(async |instance| Box::pin(services.reconcile(self.operator.document, &runtime.docker, self.claim, (instance.name(), false), Some(&settled))).await.err());
            let failed = join_all(reconciling).await;
            DeploymentError::all(failed.into_iter().flatten().chain(unsettled.into_inner()))
        });
        DeploymentError::all(join_all(creating).await.into_iter().filter_map(Result::err))
    }

    async fn drawn(
        &self,
        host: &Host<'_>,
        services: &Services<'_>,
        connectivity: &Connectivity,
        taken: &BTreeSet<NonZero<u16>>,
        (owners, blocked): (Option<&BTreeSet<Address>>, &BTreeSet<Address>),
        kept: &BTreeSet<String>,
    ) -> Result<Operations, DeploymentError> {
        let (id, project) = (&host.machine.id, &self.operator.project);
        let Runtime { connection, docker, daemon, observed, .. } = host.ready()?;
        let mut observed = match owners {
            None => observed.clone(),
            Some(_) => docker.observe_project(project, self.bound).await?,
        };
        observed.serving.extend(observed.containers.iter().filter(|held| name_of(held).is_some_and(|name| kept.contains(name))).filter_map(|held| held.id.clone()));
        observed.retain_others = !self.is_complete();
        let state = self.claim.state();
        let (record, unavailable) = services.credentials(state.services.clone(), &state.volumes, Some(id.name()), &observed, Some((docker, &self.renames))).await;
        let is_drawn = |instance: &Name| {
            let address = services.address(instance);
            !matches!(self.review, crate::plan::Review::Recovery(_))
                && self.deployment.basis.scope.writes(&address)
                && !blocked.contains(&address)
                && owners.is_none_or(|owners| owners.contains(&address))
                && unavailable.iter().all(|(owner, _)| *owner != address)
        };
        let reserve = async |port: NonZero<u16>| match connection.forward_remote(SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())).into(), None).await {
            Err(SshError::Forward { .. }) => Ok(None),
            reserved => reserved.map(Some),
        };
        let wanted = services.ports().filter(|(part, _)| is_drawn(part)).map(|(part, port)| (part.clone(), port));
        let (assigned, reserved) = assign_ports(&record.ports(), wanted, &published(&observed.containers), taken, lasting(&BTreeSet::new()), reserve).await?;
        let record = record.with_ports(assigned);
        let closed = join_all(reserved.into_iter().map(Forward::close)).await;
        DeploymentError::all(closed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
        let (declared, private) = (host.target.containers.as_slice(), connectivity.publications.get(id));
        let placed = resources::replicas(&self.placement);
        let is_left = |replica: &Replica| {
            let is_unplaced = self.placement.refused.is_empty() && !placed.contains(replica);
            is_unplaced && replica.machine.as_ref() == Some(id.name()) && self.claim.writes(&replica.owner) && state.services.server(&replica.owner).is_none()
        };
        let keeping = self.claim.update(|next| {
            next.forget_gone(&observed, is_left);
            next.services.instances.extend(services.names().filter(|part| is_drawn(part)).filter_map(|part| Some((part.clone(), record.instances.get(part)?.clone()))));
            Ok::<_, DeploymentError>(())
        });
        keeping.await?;
        let serving = retained_backends(&state)?.remove(id.name()).unwrap_or_default();
        let routed = Routed { origin: self.paths(|paths| ingress::origin(paths, id))?, placement: &self.placement, serving: &serving };
        let image = |image: &_| self.deployment.artifacts.images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into());
        let mounts = containers::mounts(Some(self.claim), &state.volumes, (docker, project, &observed), Some(id.name()), declared, &image).await?;
        let environments = declared
            .iter()
            .filter(|container| !self.routes_container(&Address::from(&container.id)))
            .map(|container| self.values().container(container))
            .filter(|program| !program.is_deferred())
            .map(|program| (program.owner().clone(), program.resolve(&Unstarted)))
            .collect();
        let machine = ContainerHost {
            files: self.host,
            docker,
            daemon,
            machine: Some(id.name()),
            declared,
            ingress: Some(routed),
            ports: BTreeMap::new(),
            private,
            mounts,
            environments,
            lifetime: ServiceLifetime::Durable,
        };
        let operations = services.changes(&machine, &record, unavailable, observed, image).await?;
        let operations = match self.review {
            crate::plan::Review::Recovery(_) => operations.of(|owner| owner.kind() == Kind::Container)?,
            _ => operations,
        };
        let recording = self.claim.update(|next| {
            operations.record(self.claim, Some(id.name()), next);
            Ok::<_, DeploymentError>(())
        });
        recording.await.map(|()| operations)
    }

    async fn contents(&self, on: &Name, instance: &Instance<InstancePlacement>, step: Option<&Step<'_, Address, DeploymentError>>) -> Result<bool, DeploymentError> {
        let host = self.host(on)?;
        let (services, refused) = self.resolved(host);
        let failed = refused.into_iter().filter(|(owner, _)| instance.shares.iter().any(|share| share.owner == *owner));
        let settled = step.map(|step| move |owner: &Address, result| settle(step, owner, result));
        match &settled {
            Some(settled) => failed.for_each(|(owner, error)| settled(&owner, Err(error))),
            None => DeploymentError::all(failed.map(|(_, error)| error))?,
        }
        services.reconcile(self.operator.document, &host.ready()?.docker, self.claim, (instance.name(), step.is_none()), settled).await
    }

    // --- [DATABASES]

    pub(super) async fn database(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let name = instance.name();
        let left = |leaves: bool| self.leaving.lock().extend(leaves.then(|| address.clone()));
        if let Hosting::Machine { on, .. } = &instance.placed.hosting {
            if matches!(self.review, crate::plan::Review::Recovery(_)) {
                return Ok(());
            }
            return step.bounded(Box::pin(self.contents(on.name(), instance, Some(step)))).await?.map(left);
        }
        let change = self.inventory.managed.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
        let taken = Identities::of(self.state, step).held(&address.child(Segment::Runtime))?;
        let Shared { endpoint, databases, reconciled: Reconciled { leaves_databases, failures, .. } } =
            Box::pin(share((change, taken), instance, &self.operator, self.claim, &|owner| self.includes(owner), false, (self.bound, step))).await?;
        self.databases.get(name).into_iter().for_each(|cell| drop(cell.set(endpoint.clone())));
        databases.into_iter().for_each(|(owner, result)| settle(step, &owner, result));
        DeploymentError::all(failures).map(|()| left(leaves_databases))
    }

    pub(super) async fn release_shares(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let (unclaimed, leaves) = (unclaimed(instance, &self.claim.state()), self.leaving.lock().contains(&instance.address()));
        match (&instance.placed.hosting, self.inventory.managed.get(instance.name())) {
            _ if unclaimed.is_empty() && !leaves => return Ok(()),
            (Hosting::Machine { on, .. }, _) => {
                step.bounded(Box::pin(self.contents(on.name(), instance, None))).await??;
            }
            (Hosting::Provider(_), Some(change)) if change.held.is_some() => {
                let Shared { reconciled: Reconciled { failures, .. }, .. } =
                    Box::pin(share((change, None), instance, &self.operator, self.claim, &|owner| self.includes(owner), true, (self.bound, step))).await?;
                DeploymentError::all(failures)?;
            }
            (Hosting::Provider(_) | Hosting::Unserved(_), _) => return Ok(()),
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

    fn selects_daemon(&self, address: &Address) -> bool { self.includes(address) && self.waits_for(address).is_none() && !self.deployment.leaves_out(address) }

    pub(super) async fn supervise(&self, name: &Name, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (runtime, state, project, target) = (host.ready()?, self.claim.state(), &self.operator.project, self.named.id.name());
        let machine = zirbana_machine::Machine::from(runtime.connection.clone());
        let locating = async {
            match &runtime.installed {
                Some((destination, _)) => Ok(destination.clone()),
                None => Destination::read(&machine, name).await,
            }
        };
        let serves = self.serves(&self.placement, name);
        let relaying = async {
            if !serves {
                return Ok(None);
            }
            let mut relays = crate::services::postgres::queues::relays::Relays::new(&host.target.instances);
            let restoring = continuity::lost_machine::databases_awaiting(&state)?;
            relays.retain((&runtime.docker, project), (&state.services, &restoring), self.awaited(host).await?, self.bound).await?;
            Ok(runtime.installed.as_ref().map(|(_, version)| relays.daemon(&state.services, version)).transpose()?.flatten())
        };
        let (destination, relay) = tokio::join!(locating, Box::pin(relaying));
        let (destination, (relay, unrelayed)) = (destination?, parted(relay));
        let includes = |address: &Address| self.selects_daemon(address);
        let selected = related(&self.placement.resources.daemons, &host.machine.id, includes);
        let programs = located(&machine, Manager::Systemd.default_path().as_ref(), selected, Some(target), self.bound).await;
        let ((here, failures), unlocated) = parted(programs.map(|located| (located.daemons, located.failures)));
        let volumes = continuity::schedule::volumes(&self.placement, &host.machine.id);
        let archive = serves.then(|| continuity::schedule::service(&self.operator, self.named, &host.target.instances, volumes, &state));
        let prune = serves.then(|| continuity::schedule::deletion_service(&self.operator, self.named, &self.placement, &host.machine.id, &state));
        let (archive, unscheduled) = parted(archive.transpose().map(Option::flatten));
        let (prune, unretained) = parted(prune.transpose().map(Option::flatten));
        let sanitizing = OptionFuture::from(serves.then(|| continuity::schedule::sanitized_service(&self.operator, self.named, &host.target.instances, &state)));
        let (sanitizing, unsanitized) = parted(sanitizing.await.transpose().map(Option::flatten));
        let liveness = runtime.installed.as_ref().filter(|_| ingress::liveness::required(&self.placement, &host.machine.id));
        let (liveness, unobserved) = parted(liveness.map(|(_, version)| ingress::liveness::daemon(project, version)).transpose());
        let prefix = service_prefix(project);
        let (declared, unfilled) = configured(&prefix, &here, &destination.home, &self.host.root, self.values(), |owner| includes(owner) && !failures.contains_key(owner));
        let deferred = here.iter().filter(|daemon| self.values().is_bound(daemon)).map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        let blocked = failures
            .into_iter()
            .filter(|(owner, _)| includes(owner))
            .chain(unfilled)
            .map(|(owner, error)| {
                step.settle_part(&owner, Err(error));
                owner
            })
            .collect::<BTreeSet<_>>();
        let (archives, sanitizes, prunes) = (archive.is_some(), sanitizing.is_some(), prune.is_some());
        let internal = relay.iter().chain(&liveness).map(|daemon| service(&prefix, daemon, &destination.home, &self.host.root));
        let mut services = declared.into_iter().chain(internal).chain(archive).chain(sanitizing).chain(prune).collect::<Vec<_>>();
        step.admit().await?;
        let complete = self.is_complete();
        let serving = self.hosted();
        let manager = manager(machine.clone(), &destination.home);
        let installation = Collector { operator: &self.operator, environment: self.named, placement: &self.placement, state: &state, serving: &serving, machine: &host.machine.id };
        let collecting = runtime.installed.as_ref().map(|(_, version)| installation.install(&manager, version, &services, complete));
        let (collector, uncollected) = parted(OptionFuture::from(collecting).await.transpose().map(Option::flatten));
        services.extend(collector);
        let monitoring = async {
            let unit = runtime.installed.as_ref().map(|(_, version)| monitoring::unit(&self.operator, self.named, &host.machine.id, &self.placement, self.gateway.as_ref(), version));
            let located = OptionFuture::from(unit).await.transpose()?.flatten();
            OptionFuture::from(located.map(async |service| service.write(&machine).await)).await.transpose()
        };
        let (monitor, unmonitored) = parted(monitoring.await);
        let is_monitored = monitor.is_some();
        services.extend(monitor);
        let is_included = |daemon: &Id<{ Kind::Daemon }>| match daemon.name().as_ref() {
            BACKUP => unscheduled.is_none() && (archives || complete),
            BACKUP_PRUNE => unretained.is_none() && (prunes || complete),
            BACKUP_SANITIZED => unsanitized.is_none() && (sanitizes || complete),
            COLLECTOR => uncollected.is_none() && (collection::requested(self.named) || complete),
            MONITOR => unmonitored.is_none() && (is_monitored || complete),
            LIVENESS => unobserved.is_none() && (liveness.is_some() || complete),
            OUTBOX_RELAY => unrelayed.is_none() && (relay.is_some() || complete),
            _ => {
                let address = Address::from(daemon);
                unlocated.is_none()
                    && !deferred.contains(&daemon)
                    && !blocked.contains(&address)
                    && includes(&address)
                    && !self.keeps(&address)
                    && (complete || here.iter().any(|held| held.id == *daemon))
            }
        };
        let supervised = supervise(&manager, &prefix, Some(target), &services, &is_included, self.bound).await;
        let removed = [(COLLECTOR, !collection::requested(self.named) && uncollected.is_none()), (MONITOR, !is_monitored && unmonitored.is_none())];
        let removed = removed
            .into_iter()
            .filter_map(|(duty, stopped)| {
                let previous = changes::machine_address(name, Some(Segment::Daemon(zirbana::literal!(Name, duty))));
                let leaving = self.inventory.leaving.contains_key(&previous) || self.state.record(&previous).is_some_and(|record| !record.is_vacant());
                (stopped && leaving).then(|| zirbana_machine::files::Placement { path: crate::machines::daemons::settings_path(project, duty), content: zirbana_machine::files::Content::Absent })
            })
            .collect::<Vec<_>>();
        let stopped = supervised.is_ok() && !removed.is_empty() && complete;
        let forgotten = OptionFuture::from(stopped.then(|| manager.machine.place(removed, zirbana_machine::commands::Privilege::Root))).await.transpose().map_err(DeploymentError::from);
        if supervised.is_ok() {
            let parts = services.iter().filter_map(|service| {
                let id = Id::<{ Kind::Daemon }>::parse_name(service.id.name.strip_prefix(&prefix)?).ok()?;
                let daemon = here.iter().find(|daemon| daemon.id == id);
                let address = daemon.map_or_else(|| changes::machine_address(name, Some(Segment::Daemon(id.name().clone()))), |daemon| Address::from(&daemon.id));
                let schedule = daemon.and_then(|daemon| Some((daemon.schedule.clone()?, daemon.timeout)));
                is_included(&id).then_some((address, service, schedule))
            });
            parts.for_each(|(address, service, schedule)| {
                let previous = state.record(&address).and_then(|held| held.outputs());
                let registered = crate::machines::daemons::outputs(&manager, service, Some(name), schedule, previous);
                step.settle_part(&address, registered);
            });
        }
        DeploymentError::all([unrelayed, unlocated, supervised.err(), unscheduled, unsanitized, unretained, unobserved, uncollected, unmonitored, forgotten.err()].into_iter().flatten())
    }

    async fn awaited(&self, host: &Host<'_>) -> Result<BTreeSet<Name>, DeploymentError> {
        crate::services::postgres::queues::relays::awaited((&host.ready()?.docker, &self.operator.project), host.target.instances.iter().map(Instance::name), &self.claim.state().services, self.bound)
            .await
    }

    pub(super) async fn bound_daemon(&self, owner: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let daemon = self.placement.resources.daemons.iter().find(|daemon| Address::from(&daemon.id) == *owner).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let host = self.host(daemon.on.name())?;
        let runtime = host.ready()?;
        let machine = zirbana_machine::Machine::from(runtime.connection.clone());
        let (home, target) = (Destination::read(&machine, host.machine.id.name()).await?.home, self.named.id.name());
        let prefix = service_prefix(&self.operator.project);
        let here = related(&self.placement.resources.daemons, &daemon.on, |address| address == owner);
        let located = located(&machine, Manager::Systemd.default_path().as_ref(), here, Some(target), self.bound).await?.complete()?;
        let trust = trust(EngineHome::new(daemon.scope, &home), &self.operator.project);
        let applied = self.environment(host, &self.values().daemon(daemon), Some(trust)).await?;
        let services = located.iter().map(|held| service(&prefix, held, &home, &self.host.root)).collect::<Vec<_>>();
        let manager = manager(machine, &home);
        let state = self.claim.state();
        let previous = state.record(owner).and_then(|held| held.outputs());
        step.admit().await?;
        supervise_bound(
            &manager,
            &prefix,
            Some(target),
            services,
            (daemon.id.name(), daemon.schedule.clone().map(|schedule| (schedule, daemon.timeout)), previous, Some(daemon.on.name())),
            applied,
            self.bound,
        )
        .await
    }

    // --- [CONTAINERS]

    pub(super) async fn bound_container(&self, owner: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let container = self.placement.resources.containers.iter().find(|container| Address::from(&container.id) == *owner).ok_or_else(|| refused(owner, "is no longer declared"))?;
        let host = self.host(container.on.name())?;
        let (id, project, state, runtime) = (&host.machine.id, &self.operator.project, self.claim.state(), host.ready()?);
        let Runtime { docker, daemon, .. } = runtime;
        let mut observed = docker.observe_project(project, self.bound).await?;
        let image = |image: &_| self.deployment.artifacts.images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into());
        let environment = self.environment(host, &self.values().container(container), None).await?;
        let declared = [Container { on: (), ..container.clone() }];
        let mounts = containers::mounts(Some(self.claim), &state.volumes, (docker, project, &observed), Some(id.name()), &declared, &image).await?;
        let serving = retained_backends(&state)?.remove(id.name()).unwrap_or_default();
        observed.ready.extend(serving.iter().cloned());
        observed.serving.extend(serving.iter().cloned());
        let routed = Routed { origin: self.paths(|paths| ingress::origin(paths, id))?, placement: &self.placement, serving: &serving };
        let environments = BTreeMap::from([(owner.clone(), Ok(environment))]);
        let target = ContainerHost {
            files: self.host,
            docker,
            daemon,
            machine: Some(id.name()),
            declared: &declared,
            ingress: Some(routed),
            ports: BTreeMap::new(),
            private: None,
            mounts,
            environments,
            lifetime: ServiceLifetime::Durable,
        };
        let withdraw = async || self.withdraw_container(owner).await;
        step.admit().await?;
        let applied = containers::apply_bound(project, &target, owner, self.bound, observed, image, withdraw).await;
        let stamped = stamp(self.claim, docker, Some(id.name())).await;
        both(applied, stamped).map(|(outputs, ())| outputs)
    }

    pub(super) async fn finish_containers(&self, name: &Name, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        outlast(step, self.expiry(&self.claim.state(), |address| matches!(address.segments(), [Segment::Route(_)]))?).await?;
        let (host, project) = (self.host(name)?, &self.operator.project);
        let docker = &host.ready()?.docker;
        let finishing = async {
            let observed = docker.observe_project(project, self.bound).await?;
            let (replacing, declared) = (observed.replacing(project), host.target.containers.iter().map(|container| project.container_name(container.id.name())).collect::<BTreeSet<_>>());
            let replaced = observed.containers.iter().filter(|held| name_of(held).is_some_and(|unit| replacing.contains(unit) && declared.contains(unit)));
            let settled = join_all(replaced.filter_map(|held| held.id.as_deref()).map(async |id| docker.settle(project, id, Handover::Complete).await)).await;
            DeploymentError::all(settled.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
            if !self.unclaimed(name).is_empty() {
                let kept = self.units_beside(&self.awaited(host).await?);
                let empty = BTreeSet::new();
                let operations = self.drawn(host, &self.resolved(host).0, &self.connectivity()?, &BTreeSet::new(), (Some(&empty), &empty), &kept).await?;
                docker.apply_plan(project, operations.plan.removals(), self.bound).await?;
            }
            Ok(Outputs::default())
        };
        step.bounded(Box::pin(finishing)).await?
    }

    pub(super) async fn discard(&self, name: &Name) -> Result<(), DeploymentError> {
        let (docker, project, state) = (&self.host(name)?.ready()?.docker, &self.operator.project, self.claim.state());
        let kept = kept(&state)?;
        let serving = kept.iter().flat_map(|running| running.on(name)).collect::<BTreeSet<_>>();
        let is_ours = |held: &&ContainerSummary| project.retains(held) && application(held).is_some_and(|app| self.includes(&Segment::App(self.current(app)).into()));
        let listed = docker.project_containers(project).await?;
        let unused = listed.iter().filter(is_ours).filter_map(|held| held.id.as_deref()).filter(|id| !serving.contains(id));
        docker.remove_each(project, unused, self.bound).await?;
        let earlier = state.released().filter(|(app, _)| self.includes(app)).filter_map(|(_, request)| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
        let digests = |held: &[Running]| held.iter().filter_map(|running| running.images.get(name)).cloned().collect::<Vec<Digest>>();
        let (known, needed) = (digests(&earlier), digests(&kept));
        let current = self.apps.values().filter_map(|app| app.images().remove(name));
        discard_unneeded(docker, project, &known, &needed.into_iter().chain(current).collect::<Vec<_>>(), self.is_whole(), self.bound).await
    }
}

fn parted<Read: Default>(read: Result<Read, DeploymentError>) -> (Read, Option<DeploymentError>) { read.map_or_else(|error| (Read::default(), Some(error)), |held| (held, None)) }

pub(super) async fn await_copy(document: &Document, original: Option<Original<'_>>, copies: &BTreeMap<Address, CopiedResource>, claim: &Claim) -> Result<(), DeploymentError> {
    let switching = claim.update(|state| {
        if let (Some(DataCopy::Published(published)), Some(Original { schedules, .. })) = (&mut state.copy, original) {
            published.schedules = schedules.then(|| published.schedules.unwrap_or_else(Timestamp::now));
        }
        Ok::<_, DeploymentError>(())
    });
    switching.await?;
    await_data(document, claim, copies.keys().cloned().collect()).await
}
