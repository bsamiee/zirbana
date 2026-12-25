use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerSummary, DeviceRequest};
use futures::future::{OptionFuture, join_all};
use oci_spec::image::Digest;
use tokio::sync::{Mutex, OnceCell, Semaphore};
use zirbana::container::Container;
use zirbana::daemon::{BACKUP, Daemon, OUTBOX_RELAY};
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::published;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Docker, DockerError};
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_service_manager::Manager;
use zirbana_ssh::SshError;
use zirbana_ssh::forwarding::Forward;

use super::Deploying;
use super::graph::{Assignment, Planning};
use super::releases::outlast;
use crate::application::image::discard_unneeded;
use crate::application::{application, launching};
use crate::changes::{self, within};
use crate::containers::{self, ContainerHost, Routed};
use crate::errors::both;
use crate::hosted::{Shared, release_pools, share, unclaimed};
use crate::ingress::{self, Exposure, retained_backends};
use crate::inventory::ssh::GpuWorkloads;
use crate::inventory::{Provision, Reached, demand, ssh};
use crate::machines::bootstrap::{Destination, destination, install_remote};
use crate::machines::daemons::{located, manager, service, service_prefix, supervise};
use crate::machines::{Target, allow_registries, registries, servers};
use crate::network::connectivity::{Connectivity, Paths};
use crate::ownership::units;
use crate::record::assign_ports;
use crate::release::{Running, kept};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{Operations, settle, start};
use crate::services::postgres::Reconciled;
use crate::storage::{acquired_ip, refused, reserved};
use crate::suppliers::Identities;
use crate::{DeploymentError, continuity, worker};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Host<'run> {
    pub machine: &'run Machine,
    pub target: Target,
    pub runtime: OnceCell<Runtime>,
    pub standing: Option<&'run Reached>,
    facts: Option<&'run ssh::Observation>,
    login: OnceCell<zirbana_ssh::Client>,
    proxies: Mutex<()>,
}

pub(super) struct Runtime {
    pub connection: zirbana_ssh::Client,
    pub docker: Docker,
    pub daemon: zirbana_docker::Daemon,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub builds: Semaphore,
    pub settled: Observation,
    facts: Option<ssh::Observation>,
    installed: Option<(Destination, String)>,
    observed: Observation,
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, assignment: &'run Assignment<'run>, planning: &Planning<'run>, refusals: &BTreeMap<Address, String>) -> Self {
        let resources = &assignment.placement.resources;
        let instances = resources.instances.iter().filter(|instance| !refusals.contains_key(&instance.address())).filter_map(|instance| match &instance.placed.hosting {
            Hosting::Machine { engine, on } if *on == machine.id => Some(Instance { placed: *engine, ..instance.clone() }),
            _ => None,
        });
        let is_accepted = |id: Address| !refusals.contains_key(&id) && planning.includes(&id);
        let containers = resources.containers.iter().filter(|container| container.on == machine.id && is_accepted((&container.id).into()));
        let target = Target { instances: instances.collect(), containers: containers.map(|container| Container { on: (), ..container.clone() }).collect() };
        let (name, observed) = (machine.id.name(), &planning.inventory.machines);
        let is_reconnecting = planning.way(name).filter_map(|step| observed.get(step)?.provision).any(Provision::is_reconnecting);
        let (runtime, login, proxies) = Default::default();
        Self { machine, target, runtime, standing: assignment.machines.get(name).filter(|_| !is_reconnecting), facts: observed.get(name).and_then(|held| held.host.as_ref()), login, proxies }
    }

    fn facts(&self) -> Option<&ssh::Observation> { self.runtime.get().and_then(|runtime| runtime.facts.as_ref()).or(self.facts) }

    pub(super) fn ready(&self) -> Result<&Runtime, DeploymentError> { self.runtime.get().ok_or_else(|| servers::unsupported(self.machine, "the host is not prepared")) }
}

impl Runtime {
    pub(super) fn docker(&self, within: Option<Duration>) -> Docker { within.into_iter().fold(self.docker.clone(), Docker::with_request_timeout) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Planning<'_> {
    pub(crate) fn needed_units(&self, machine: &Name) -> BTreeSet<String> {
        let on = |held: &Id<{ Kind::Machine }>| held.name() == machine;
        let instances = self.placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(on)).map(|instance| instance.address().child(Segment::Runtime));
        let containers = self.placement.resources.containers.iter().filter(|container| on(&container.on)).map(|container| Address::from(&container.id));
        instances.chain(containers).flat_map(|address| self.units(&address)).chain(self.kept_units().iter().cloned()).collect()
    }
}

impl<'run> Deploying<'run> {
    pub(super) fn host(&self, name: &Name) -> Result<&'run Host<'run>, DeploymentError> { self.hosts.get(name).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() }) }

    // --- [CONNECTIONS]

    pub(super) async fn login(&self, host: &'run Host<'run>, step: &Step<'_, Address, DeploymentError>) -> Result<&'run zirbana_ssh::Client, DeploymentError> {
        let opened = host.login.get_or_try_init(async || match host.standing {
            Some(planned) => Ok(planned.connection.clone()),
            None => Box::pin(servers::first_login(&self.connections, host.machine, Identities::of(self.state, step))).await,
        });
        opened.await
    }

    pub(super) fn paths<T>(&self, read: impl FnOnce(&Paths<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let known = self.hosts.iter().filter(|(name, host)| host.runtime.initialized() || self.is_known(name)).filter_map(|(&name, host)| Some((name, host.facts()?))).collect::<BTreeMap<_, _>>();
        let (evidence, _) = demand::evidence(known.iter().map(|(&name, &facts)| (name, facts)), &self.inventory.peers);
        let (routes, _) = self.placement.admit(self.operator.document, self.named, &evidence);
        let addresses = known.into_iter().filter_map(|(name, facts)| Some((name, facts.addresses()?))).collect();
        read(&Paths { environment: self.named, placement: &self.placement, routes: &routes, addresses })
    }

    pub(super) async fn exposure(&self, host: &Host<'_>) -> Result<Exposure, DeploymentError> {
        let (id, state) = (&host.machine.id, self.claim.state());
        let held = state.held(&id.into())?.filter(|_| !matches!(host.machine.capacity, Capacity::Ssh(_)));
        let server = held.as_ref().map(|held| servers::located(&self.operator.accounts, &host.machine.capacity, &held.identity.id, Some(held)));
        let server = OptionFuture::from(server).await.transpose()?;
        let reserved = reserved(self.named, id).map(|address| acquired_ip(&state, &address)).collect::<Result<_, _>>()?;
        let supplied = (server.as_ref(), host.ready()?.connection.host());
        let exposure = host.facts().and_then(|facts| Exposure::of((self.named, &self.placement), id, (facts, &self.inventory.peers), supplied, reserved));
        exposure.ok_or_else(|| servers::unsupported(host.machine, "did not report the addresses its routes would answer on"))
    }

    pub(super) fn connectivity(&self) -> Result<Connectivity, DeploymentError> { self.paths(|paths| Ok(Connectivity::observe(self.operator.document, paths))) }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let id = &host.machine.id;
        let connection = self.login(host, step).await?.clone();
        let trusted = self.connections.enrolled(host.machine, self.state, &connection).await?;
        let connection = servers::initialized(host.machine, connection, self.state, within(&changes::machine(name, Some(Segment::Runtime)))).await?;
        if self.state.hosts.get(name) != Some(&trusted) {
            servers::record_host(self.claim, name, trusted).await?;
        }
        let workloads = GpuWorkloads::from_runs(project, self.placement.runs_on(id).filter(|(placed, _)| placed.gpus.is_some()));
        let standing = host.standing.filter(|planned| !planned.connection.is_closed()).and_then(|planned| planned.engine.as_ref());
        let declared = registries(self.operator.document);
        let (connection, (docker, daemon, observed), facts) = match standing {
            Some(engine) => (connection, engine.clone(), None),
            None => {
                let (connection, docker, daemon) = crate::machines::engine(connection, within(&changes::machine(name, Some(Segment::Runtime))) / 2).await?;
                let (facts, engine) = Box::pin(ssh::observe(&connection, project, &workloads, &declared, self.bound)).await?;
                self.admits(name, &facts)?;
                let (_, _, observed) = engine.ok_or_else(|| servers::unsupported(host.machine, "Docker stopped answering during preparation"))?;
                (connection, (docker, daemon, observed), Some(facts))
            }
        };
        allow_registries(&connection, &declared).await?;
        let docker = self.claim.fenced(docker);
        for (address, publication) in self.unfinished()?.into_iter().filter(|(_, publication)| publication.gateway == *id) {
            match ingress::restore(&docker, project, &publication.change).await {
                Ok(()) => self.claim.record(&address, |held| held.reject(format!("release {} replaced it", self.release.revision))).await?,
                Err(error) => tracing::error!(%address, %error, "the routes of an unfinished release remain"),
            }
        }
        let accelerators = facts.as_ref().or(host.facts).and_then(|facts| facts.accelerators.as_ref()?.as_ref().ok());
        let devices = accelerators.map(|held| workloads.claim(name, &held.inventory)).transpose()?.unwrap_or_default();
        let state = self.claim.state();
        let is_supervised = host.target.instances.iter().any(|instance| worker::exchanges(instance, &state.services)) || continuity::schedule::required(self.named, &host.target.instances).is_some();
        let scopes = host.target.engine_scopes(id, &self.placement.resources.daemons, is_supervised);
        let installing = OptionFuture::from((!scopes.is_empty()).then(async || {
            let destination = destination(&connection.clone().into(), name).await?;
            self.claim.admit().await?;
            let version = install_remote(&connection, name, &destination, &self.host.engine, &self.checksums, &scopes).await?;
            Ok::<_, DeploymentError>(version.map(|version| (destination, version)))
        }));
        let settling = async {
            let (is_replacing, bridge) = (!observed.replacing(project).is_empty(), project.network());
            if is_replacing {
                docker.recover_replacements(project, |unit| self.owns(unit)).await?;
            }
            let is_joined = observed.networks.iter().any(|held| held.name.as_ref() == Some(&bridge.name)) || self.placement.runs_on(id).next().is_none();
            if !is_joined {
                docker.ensure_network(&project.namespace, bridge).await?;
            }
            Ok::<_, DeploymentError>(if is_replacing || !is_joined { docker.observe_project(project, self.bound).await? } else { observed })
        };
        let (joined, placed) = tokio::join!(Box::pin(settling), Box::pin(installing));
        let (current, installed) = both(joined, placed.transpose().map(Option::flatten))?;
        let ready = kept(&state)?.iter().flat_map(|running| running.on(name)).map(str::to_owned).collect();
        let released = state.releasing().filter(|request| request.outcome.is_some()).filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
        let serving = released.iter().flat_map(|running| running.on(name)).map(str::to_owned).chain(retained_backends(&state)?.remove(name).unwrap_or_default()).collect();
        let settled = Observation { ready, ..launching(current.clone(), serving) };
        let builds = Semaphore::new(daemon.info.ncpu.and_then(|count| usize::try_from(count).ok()).unwrap_or(1).max(1));
        drop(host.runtime.set(Runtime { connection, docker, daemon, devices, builds, settled, facts, installed, observed: current }));
        Ok(())
    }

    fn admits(&self, name: &Name, facts: &ssh::Observation) -> Result<(), DeploymentError> {
        let (evidence, _) = demand::evidence([(name, facts)], []);
        let concerns = |conflict: &PlacementConflict| conflict.machine() == Some(name) && !matches!(conflict, PlacementConflict::Unreachable { .. });
        let conflicts = match self.placement.admit(self.operator.document, self.named, &evidence).1 {
            Ok(()) => Vec::new(),
            Err(PlanError::Conflicts(conflicts)) => conflicts.into_iter().filter(concerns).map(|conflict| conflict.to_string()).collect(),
            Err(error) => return Err(error.into()),
        };
        conflicts.is_empty().ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: conflicts.join(", ") })
    }

    // --- [SERVICES]

    fn resolved(&self, host: &'run Host<'run>) -> (Services<'run>, Vec<(Address, DeploymentError)>) {
        let capacity = host.runtime.get().and_then(|runtime| Some(Size(NonZero::new(u64::try_from(runtime.daemon.info.mem_total?).ok()?)?)));
        let memory = |instance: &Instance| self.placement.service_memory(&instance.address(), capacity);
        Services::resolve(&self.operator.project, &host.target.instances, &self.named.postgres, self.bound, &self.deployment.artifacts.schemas, memory)
    }

    pub(super) async fn serve(&self, name: &Name, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (services, refused) = self.resolved(host);
        refused.into_iter().filter(|(owner, _)| owner.kind() == Kind::Instance).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let connectivity = self.connectivity()?;
        let prepare = async |taken: &BTreeSet<_>, owners: Option<&BTreeSet<Address>>| {
            let operations = self.drawn(host, &services, &connectivity, taken, owners, self.kept_units()).await?;
            let operations = Operations { plan: operations.plan.without_removals(), ..operations };
            Ok(operations.of(|owner| self.includes(owner))?)
        };
        let (docker, project) = (&host.ready()?.docker, &self.operator.project);
        let started = start(docker, project, self.bound, &services.reserved_ports(), prepare, self.claim, step).await;
        let recording = async {
            let observed = docker.observe_project(project, self.bound).await?;
            let keeping = self.claim.update(|next| {
                next.kept = containers::volumes(project, name, &host.target.containers, &observed, &next.kept, |owner| self.claim.writes(owner));
                Ok::<_, DeploymentError>(())
            });
            keeping.await
        };
        started.and(recording.await)
    }

    async fn drawn(
        &self,
        host: &Host<'_>,
        services: &Services<'_>,
        connectivity: &Connectivity,
        taken: &BTreeSet<NonZero<u16>>,
        owners: Option<&BTreeSet<Address>>,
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
        let (record, refused) = services.credentials(state.services.clone(), &observed);
        let is_drawn = |instance: &Name| {
            let address = services.address(instance);
            self.claim.writes(&address) && owners.is_none_or(|owners| owners.contains(&address)) && refused.iter().all(|(owner, _)| *owner != address)
        };
        let reserve = async |port: Option<NonZero<u16>>| match connection.forward_remote(SocketAddr::from((Ipv4Addr::LOCALHOST, port.map_or(0, NonZero::get))).into(), None).await {
            Err(SshError::Forward { .. }) if port.is_some() => Ok(None),
            reserved => reserved.map(|reserved| Some((reserved.address().port()?, reserved))),
        };
        let wanted = services.ports().filter(|(part, _)| is_drawn(part));
        let (record, _, reserved) = assign_ports(record, wanted, &published(&observed.containers), taken, reserve).await?;
        let closed = join_all(reserved.into_iter().map(Forward::close)).await;
        DeploymentError::all(closed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
        let (declared, private) = (host.target.containers.as_slice(), connectivity.publications.get(id));
        let keeping = self.claim.update(|next| {
            next.kept = containers::volumes(project, id.name(), declared, &observed, &next.kept, |owner| self.claim.writes(owner));
            next.volumes.extend(services.volumes().filter(|volume| is_drawn(volume)).map(|volume| (volume.clone(), id.name().clone())));
            next.services.instances.extend(services.names().filter(|part| is_drawn(part)).filter_map(|part| Some((part.clone(), record.instances.get(part)?.clone()))));
            Ok::<_, DeploymentError>(())
        });
        keeping.await?;
        let serving = retained_backends(&state)?.remove(id.name()).unwrap_or_default();
        let routed = Routed { origin: self.paths(|paths| ingress::origin(paths, id))?, containers: &self.routed_containers, serving: &serving };
        let storage = self.claim.state().kept.iter().filter(|(_, held)| held.machine == *id.name()).map(|(owner, held)| (owner.clone(), held.paths.clone())).collect();
        let machine = ContainerHost { files: self.host, docker, daemon, declared, ingress: Some(routed), private, kept: storage, lifetime: ServiceLifetime::Durable };
        let image = |image: &_| self.deployment.artifacts.images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into());
        services.changes(&machine, &record, refused, observed, image).await
    }

    async fn contents(&self, on: &Name, instance: &Name, retires: bool, settled: impl Fn(&Address, Result<(), DeploymentError>)) -> Result<bool, DeploymentError> {
        let host = self.host(on)?;
        let (services, refused) = self.resolved(host);
        refused.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        let services = services.contents(instance, |owner| self.includes(owner));
        services.reconcile(self.operator.document, &host.ready()?.docker, &host.proxies, self.claim, retires, settled).await
    }

    // --- [DATABASES]

    pub(super) async fn database(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let name = instance.name();
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        let left = |leaves: bool| self.leaving.lock().extend(leaves.then(|| address.clone()));
        if let Hosting::Machine { on, .. } = &instance.placed.hosting {
            return Box::pin(self.contents(on.name(), name, false, settled)).await.map(left);
        }
        let change = self.inventory.managed.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
        let taken = Identities::of(self.state, step).held(&address.child(Segment::Runtime))?;
        let Shared { endpoint, databases, reconciled: Reconciled { leaves_databases, failures } } =
            Box::pin(share((change, taken), instance, &self.operator, self.claim, &|owner| self.includes(owner), false, self.bound)).await?;
        self.databases.get(name).into_iter().for_each(|cell| drop(cell.set(endpoint.clone())));
        databases.into_iter().for_each(|(owner, result)| settled(&owner, result));
        DeploymentError::all(failures).map(|()| left(leaves_databases))
    }

    pub(super) async fn release_shares(&self, address: &Address) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let (unclaimed, leaves) = (unclaimed(instance, &self.claim.state()), self.leaving.lock().contains(&instance.address()));
        match (&instance.placed.hosting, self.inventory.managed.get(instance.name())) {
            _ if unclaimed.is_empty() && !leaves => Ok(()),
            (Hosting::Machine { on, .. }, _) => self.contents(on.name(), instance.name(), true, |_, _| ()).await.map(drop),
            (Hosting::Provider(_), Some(change)) if change.held.is_some() => {
                let Shared { reconciled: Reconciled { failures, .. }, .. } =
                    Box::pin(share((change, None), instance, &self.operator, self.claim, &|owner| self.includes(owner), true, self.bound)).await?;
                let released = release_pools(change, &unclaimed, &self.operator.accounts).await;
                both(DeploymentError::all(failures), released).map(drop)
            }
            (Hosting::Provider(_) | Hosting::Unserved(_), _) => Ok(()),
        }
    }

    // --- [SUPERVISION]

    pub(super) async fn supervise(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (runtime, state, project, target) = (host.ready()?, self.claim.state(), &self.operator.project, self.named.id.name());
        let machine = zirbana_machine::Machine::from(runtime.connection.clone());
        let locating = async {
            match &runtime.installed {
                Some((destination, _)) => Ok(destination.clone()),
                None => destination(&machine, name).await,
            }
        };
        let relaying = async {
            let mut relays = worker::Relays::new(&host.target.instances);
            relays.retain((&runtime.docker, project), &state.services, self.awaited(host).await?, self.bound).await?;
            Ok(runtime.installed.as_ref().map(|(_, version)| relays.daemon(&state.services, version)).transpose()?.flatten())
        };
        let (destination, relay) = tokio::join!(locating, Box::pin(relaying));
        let (destination, (relay, unrelayed)) = (destination?, parted(relay));
        let here = self.placement.resources.daemons.iter().filter(|daemon| daemon.on == host.machine.id).cloned().map(|daemon| Daemon { on: (), ..daemon }).collect();
        let (here, unlocated) = parted(located(&machine, Manager::Systemd.default_path().as_ref(), here, Some(target), self.bound).await);
        let (archive, unscheduled) = parted(continuity::schedule::service(&self.operator, self.named, &host.target.instances, &state.services));
        let is_included = |daemon: &Id<{ Kind::Daemon }>| match daemon.name().as_ref() {
            BACKUP => unscheduled.is_none(),
            OUTBOX_RELAY => unrelayed.is_none(),
            _ => unlocated.is_none() && self.includes(&daemon.into()) && !self.keeps(&daemon.into()),
        };
        let prefix = service_prefix(project);
        let services = here.iter().chain(&relay).map(|daemon| service(&prefix, daemon, &destination.home, &self.host.root)).chain(archive).collect::<Vec<_>>();
        self.claim.admit().await?;
        let supervised = supervise(&manager(machine, &destination.home), &prefix, Some(target), &services, &is_included, self.bound).await;
        DeploymentError::all([unrelayed, unlocated, supervised.err(), unscheduled].into_iter().flatten())
    }

    async fn awaited(&self, host: &Host<'_>) -> Result<BTreeSet<Name>, DeploymentError> {
        worker::awaited((&host.ready()?.docker, &self.operator.project), host.target.instances.iter().map(Instance::name), &self.claim.state().services, self.bound).await
    }

    // --- [CONTAINERS]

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
                let kept = self.awaited(host).await?.iter().flat_map(|instance| units(project, instance)).chain(self.kept_units().iter().cloned()).collect();
                let operations = self.drawn(host, &self.resolved(host).0, &self.connectivity()?, &BTreeSet::new(), Some(&BTreeSet::new()), &kept).await?;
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
