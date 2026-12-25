use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerInspectResponse, ContainerSummary, DeviceRequest};
use futures::future::{OptionFuture, join_all};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use tokio::sync::{Mutex, OnceCell, Semaphore};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, OUTBOX_RELAY};
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::published;
use zirbana_docker::images::Image;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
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
use crate::application::image::is_built_for;
use crate::application::seeds::Contents;
use crate::application::{application, launching};
use crate::changes::{self, within};
use crate::containers::ContainerHost;
use crate::errors::both;
use crate::ingress::{ContainerScope, Gateway, retained_backends};
use crate::inventory::ssh::GpuWorkloads;
use crate::inventory::{Provision, Reached, demand, ssh};
use crate::machines::bootstrap::{Destination, destination, install_remote};
use crate::machines::connections::enrolled;
use crate::machines::daemons::{located, manager, supervise};
use crate::machines::{Target, servers};
use crate::network::connectivity::{Connectivity, Paths};
use crate::record::{Record, assign_ports};
use crate::release::{Running, kept};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{Operations, settle, start};
use crate::storage::refused;
use crate::{DeploymentError, continuity, worker};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Host<'run> {
    pub machine: &'run Machine,
    pub target: Target,
    pub runtime: OnceCell<Runtime>,
    planned: Option<&'run Reached>,
    provision: Option<Provision>,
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
        let (name, known) = (machine.id.name(), planning.inventory.machines.get(machine.id.name()));
        let (runtime, login, proxies) = Default::default();
        Self { machine, target, runtime, planned: assignment.machines.get(name), provision: known.and_then(|held| held.provision), facts: known.and_then(|held| held.host.as_ref()), login, proxies }
    }

    fn standing(&self) -> Option<&'run Reached> { self.planned.filter(|_| !self.provision.is_some_and(Provision::is_reconnecting)) }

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

    pub(super) async fn login(&self, host: &'run Host<'run>) -> Result<&'run zirbana_ssh::Client, DeploymentError> {
        let opened = host.login.get_or_try_init(async || match (host.standing(), &host.machine.capacity) {
            (Some(planned), _) => Ok(planned.connection.clone()),
            (None, Capacity::Ssh(_)) => Err(servers::unsupported(host.machine, "the SSH connection was not resolved")),
            (None, _) => Box::pin(servers::first_login(&self.connections, host.machine, &self.claim.state())).await,
        });
        opened.await
    }

    pub(super) fn paths<T>(&self, read: impl FnOnce(&Paths<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let known = self.hosts.iter().filter(|(name, host)| host.runtime.initialized() || self.is_known(name)).filter_map(|(&name, host)| Some((name, host.facts()?))).collect::<BTreeMap<_, _>>();
        let (evidence, _) = demand::evidence(known.iter().map(|(&name, &facts)| (name, facts)), &self.inventory.peers);
        let (routes, _) = self.placement.admit(self.operator.document, self.named, &evidence);
        let interfaces = known.into_iter().map(|(name, facts)| (name, &facts.connectivity.0)).collect();
        let state = self.claim.state();
        let peerings = state.standing().filter_map(|address| if let [Segment::Network(network), Segment::Peering(peer)] = address.segments() { Some((network.clone(), peer.clone())) } else { None });
        let (attachments, peerings) = (self.topology.attachments(&state)?, peerings.collect());
        read(&Paths { environment: self.named, placement: &self.placement, routes: &routes, interfaces, attachments: &attachments, peerings: &peerings })
    }

    pub(super) fn connectivity(&self) -> Result<Connectivity, DeploymentError> { self.paths(|paths| Ok(Connectivity::observe(self.operator.document, paths))) }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name) -> Result<(), DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let (id, recorded) = (&host.machine.id, self.claim.state());
        let connection = self.login(host).await?.clone();
        let trusted = enrolled(host.machine, &recorded, &connection)?;
        let connection = servers::initialized(host.machine, connection, &recorded, within(&changes::machine(name, Some(Segment::Runtime)))).await?;
        if recorded.hosts.get(name) != Some(&trusted) {
            servers::record_host(self.claim, name, trusted).await?;
        }
        let workloads = GpuWorkloads::from_runs(project, self.placement.runs_on(id).filter(|(placed, _)| placed.gpus.is_some()));
        let standing = host.standing().filter(|planned| planned.connection.host() == connection.host() && !planned.connection.is_closed()).and_then(|planned| planned.engine.as_ref());
        let (connection, (docker, daemon, observed), facts) = match standing {
            Some(engine) => (connection, engine.clone(), None),
            None => {
                let (connection, docker, daemon) = crate::machines::engine(connection, within(&changes::machine(name, Some(Segment::Runtime))) / 2).await?;
                let (facts, engine) = ssh::observe(&connection, project, &workloads, self.bound).await?;
                self.admits(name, &facts)?;
                let (_, _, observed) = engine.ok_or_else(|| servers::unsupported(host.machine, "Docker stopped answering during preparation"))?;
                (connection, (docker, daemon, observed), Some(facts))
            }
        };
        for (address, publication) in self.unfinished()?.into_iter().filter(|(_, publication)| publication.gateway == *id) {
            match Gateway::new(&docker, project, id).restore(&publication).await {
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
        let settled = launching(current.clone(), retained_backends(&state)?.remove(name).unwrap_or_default());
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
            let (record, operations) = self.drawn(host, &services, &connectivity, taken, owners).await?;
            Ok((record, operations.without_removals().of(|owner| self.includes(owner))))
        };
        start(&host.ready()?.docker, &self.operator.project, self.bound, &services.reserved_ports(), prepare, self.claim, step).await
    }

    async fn drawn(
        &self,
        host: &Host<'_>,
        services: &Services<'_>,
        connectivity: &Connectivity,
        taken: &BTreeSet<NonZero<u16>>,
        owners: Option<&BTreeSet<Address>>,
    ) -> Result<(Record, Operations), DeploymentError> {
        let (id, project) = (&host.machine.id, &self.operator.project);
        let Runtime { connection, docker, daemon, observed, .. } = host.ready()?;
        let mut observed = match owners {
            None => observed.clone(),
            Some(_) => docker.observe_project(project, self.bound).await?,
        };
        let kept = self.kept_units();
        observed.serving.extend(observed.containers.iter().filter(|held| name_of(held).is_some_and(|name| kept.contains(name))).filter_map(|held| held.id.clone()));
        observed.retain_others = !self.is_complete();
        let state = self.claim.state();
        let (record, refused) = services.credentials(state.services.clone(), &observed);
        let is_drawn = |instance: &Name| {
            let address = services.address(instance);
            self.claim.writes(&address) && owners.is_none_or(|owners| owners.contains(&address)) && refused.iter().all(|(owner, _)| *owner != address)
        };
        let reserve = async |port: Option<NonZero<u16>>| match connection.forward_remote((Ipv4Addr::LOCALHOST, port.map_or(0, NonZero::get)).into(), None).await {
            Err(SshError::Forward { .. }) if port.is_some() => Ok(None),
            reserved => reserved.map(|reserved| Some((reserved.port(), reserved))),
        };
        let wanted = services.ports().filter(|(part, _)| is_drawn(part));
        let (record, _, reserved) = assign_ports(record, wanted, &published(&observed.containers), taken, reserve).await?;
        let closed = join_all(reserved.into_iter().map(Forward::close)).await;
        DeploymentError::all(closed.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
        let keeping = self.claim.update(|next| {
            next.volumes.extend(services.volumes().filter(|volume| is_drawn(volume)).map(|volume| (volume.clone(), id.name().clone())));
            next.services.instances.extend(services.names().filter(|part| is_drawn(part)).filter_map(|part| Some((part.clone(), record.instances.get(part)?.clone()))));
            Ok::<_, DeploymentError>(())
        });
        keeping.await?;
        let retained = retained_backends(&state)?.remove(id.name()).unwrap_or_default();
        let scope = ContainerScope { origin: self.paths(|paths| crate::ingress::origin(paths, id))?, routed: &self.routed_containers, retained: Some(&retained) };
        let (declared, private) = (host.target.containers.as_slice(), connectivity.publications(id));
        let machine = ContainerHost { files: self.host, docker, daemon, declared, ingress: Some(scope), private, lifetime: ServiceLifetime::Durable };
        let image = |image: &_| self.deployment.artifacts.images.get(image).cloned().ok_or_else(|| DockerError::Missing { subject: image.whole() }.into());
        let operations = services.changes(&machine, &record, refused, observed, image).await?;
        Ok((record, operations))
    }

    async fn contents(&self, on: &Name, instance: &Name, retires: bool, settled: impl Fn(&Address, Result<(), DeploymentError>)) -> Result<(), DeploymentError> {
        let host = self.host(on)?;
        let (services, refused) = self.resolved(host);
        refused.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        let apps = self.placement.runs_on(&host.machine.id).map(|(placed, _)| placed.process.app.clone()).collect::<BTreeSet<_>>();
        let services = services.contents(instance, |owner| self.includes(owner));
        let (docker, instances, assigned) = (&host.ready()?.docker, host.target.instances.as_slice(), Some((apps, &host.machine.id)));
        Contents { docker, document: self.operator.document, instances, assigned, proxies: &host.proxies, claim: self.claim }.reconcile(&services, retires, settled).await
    }

    // --- [DATABASES]

    pub(super) async fn database(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let name = instance.name();
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        if let Hosting::Machine { on, .. } = &instance.placed.hosting {
            return Box::pin(self.contents(on.name(), name, false, settled)).await;
        }
        let change = self.inventory.managed.get(name).ok_or_else(|| PlanError::unrecorded(name))?;
        let (endpoint, failed) = Box::pin(crate::hosted::share(change, instance, &self.operator.accounts, self.claim, &|owner| self.includes(owner), self.bound)).await?;
        self.databases.get(name).into_iter().for_each(|cell| drop(cell.set(endpoint.clone())));
        failed.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        Ok(())
    }

    pub(super) async fn release_shares(&self, address: &Address) -> Result<(), DeploymentError> {
        let instance = self.placement.instance(address).ok_or_else(|| refused(address, "is no longer declared"))?;
        match (&instance.placed.hosting, self.inventory.managed.get(instance.name())) {
            (Hosting::Machine { on, .. }, _) => self.contents(on.name(), instance.name(), true, |_, _| ()).await,
            (Hosting::Provider(_), Some(change)) => {
                let state = self.claim.state();
                crate::hosted::release_pools(change, address, &crate::hosted::unclaimed(instance, &state), &self.operator.accounts, &state).await
            }
            (Hosting::Provider(_), None) => Ok(()),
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
        let mut relays = worker::routes(&host.target.instances, name)?;
        let (destination, retained) = tokio::join!(locating, relays.retain((&runtime.docker, project), &state.services, self.bound));
        let (destination, ()) = both(destination, retained)?;
        let relay = runtime.installed.as_ref().map(|(_, version)| relays.daemon(&host.machine.id, &state.services, version)).transpose()?.flatten();
        let wanted = self.placement.resources.daemons.iter().cloned().chain(relay).filter(|daemon| daemon.on == host.machine.id).map(|daemon| Daemon { on: (), ..daemon }).collect();
        let is_included = |daemon: &Id<{ Kind::Daemon }>| daemon.name().as_ref() == OUTBOX_RELAY || self.includes(&daemon.into()) && !self.keeps(&daemon.into());
        let supervising = async {
            let wanted = located(&machine, Manager::Systemd.default_path().as_ref(), wanted, Some(target), self.bound).await?;
            supervise(&manager(machine.clone(), &destination.home), &self.host.root, project, Some(target), &wanted, &is_included, self.bound).await
        };
        let (instances, secrets) = (&host.target.instances, &self.operator.held.names);
        let scheduling = continuity::schedule::schedule(&machine, &destination.home, &self.operator.document.backend, self.named, instances, &state.services, secrets);
        let (supervised, scheduled) = tokio::join!(Box::pin(supervising), scheduling);
        both(supervised, scheduled).map(drop)
    }

    // --- [CONTAINERS]

    pub(super) async fn finish_containers(&self, name: &Name, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        self.outlast(step, |address| matches!(address.segments(), [Segment::Route(_)])).await?;
        let (host, project) = (self.host(name)?, &self.operator.project);
        let Runtime { docker, settled, .. } = host.ready()?;
        let finishing = async {
            let kept = self.state.records.keys().filter(|address| self.keeps(address)).filter_map(|address| Id::<{ Kind::Container }>::try_from(address).ok()).collect::<Vec<_>>();
            let desired = host.target.containers.iter().map(|container| &container.id).chain(&kept).collect();
            let scope = ContainerScope { origin: None, routed: &self.routed_containers, retained: Some(&settled.serving) };
            scope.completed((docker, project), &docker.observe_project(project, self.bound).await?, &desired).await?;
            if self.has_undeclared(name) {
                let (needed, observed) = (self.needed_units(name), docker.observe_project(project, self.bound).await?);
                let is_needed = |held: &&ContainerInspectResponse| ContainerScope::declared(project, held).is_none_or(|id| needed.contains(&project.container_name(id.name())));
                let standing = observed.containers.iter().filter(is_needed).filter_map(|held| held.id.clone());
                let serving = standing.chain(retained_backends(&self.claim.state())?.remove(name).unwrap_or_default()).collect();
                docker.apply_plan(project, Plan::new(project, &[], &[], &Observation { serving, ..observed })?, self.bound).await?;
            }
            Ok(Outputs::default())
        };
        step.bounded(Box::pin(finishing)).await?
    }

    pub(super) async fn discard(&self, name: &Name) -> Result<(), DeploymentError> {
        let (Runtime { docker, daemon, .. }, project, state) = (self.host(name)?.ready()?, &self.operator.project, self.claim.state());
        let kept = kept(&state)?;
        let serving = kept.iter().flat_map(|running| running.on(name)).collect::<BTreeSet<_>>();
        let is_ours = |held: &&ContainerSummary| project.retains(held) && application(held).is_some_and(|app| self.includes(&Segment::App(self.current(app)).into()));
        let listed = docker.project_containers(project).await?;
        let unused = listed.iter().filter(is_ours).filter_map(|held| held.id.as_deref()).filter(|id| !serving.contains(id));
        docker.remove_each(project, unused, self.bound).await?;
        let earlier = state.released().filter(|(app, _)| self.includes(app)).filter_map(|(_, request)| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
        let runs = |releases: &[Running], image: &Image| releases.iter().filter_map(|running| running.images.get(name)).any(|digest| image.has_digest(digest));
        let (builds, declared) = (&self.deployment.artifacts.builds, &self.deployment.artifacts.images);
        let moving = builds.restored.values().filter_map(|(_, images)| images.get(name)).chain(declared.values()).collect::<Vec<_>>();
        let began = daemon.info.system_time.as_deref().and_then(|at| at.parse::<Timestamp>().ok()).map_or(self.host.started, |at| at.min(self.host.started));
        let is_needed = |image: &Image| runs(&kept, image) || moving.iter().any(|next| image.has_digest(&next.digest)) || image.tagged.is_some_and(|tagged| tagged >= began);
        let is_pinned = |image: &Image| image.names.iter().all(|stated| stated.parse::<Reference>().is_ok_and(|reference| reference.digest().is_some()));
        let is_candidate = |image: &Image| {
            let is_built = is_built_for(self.operator.document.backend.as_ref(), image);
            is_built && self.is_whole() || (is_built || is_pinned(image)) && runs(&earlier, image)
        };
        let pruned = docker.prune_images(|image| !is_candidate(image) || is_needed(image), self.bound).await?;
        tracing::info!(machine = %name, images = pruned.len(), "removed what no release needs");
        Ok(())
    }
}
