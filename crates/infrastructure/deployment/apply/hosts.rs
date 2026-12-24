use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use bollard::models::DeviceRequest;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use tokio::sync::{OnceCell, Semaphore};
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, ProcessReference, Segment};
use zirbana_docker::containers::ports::published;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, Label};
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::postgres::POOLER;
use zirbana_placement::services::Hosting;
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_ssh::forwarding::Forward;

use super::Deploying;
use crate::application::{launching, seeds};
use crate::ingress::{ContainerScope, Gateway};
use crate::inventory::ssh::GpuWorkloads;
use crate::inventory::{Provision, Reached, demand, ssh};
use crate::journal::OperationTarget;
use crate::machines::bootstrap::{Destination, destination, install_remote};
use crate::machines::connections::enrolled;
use crate::machines::{Target, servers};
use crate::network::connectivity::{Connectivity, Paths};
use crate::ownership::{labelled, unit};
use crate::provisioning::Provisioning;
use crate::record::{Instance, Record};
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{Operations, start};
use crate::services::{Services, record_instance};
use crate::{DeploymentError, continuity, worker};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Host<'run> {
    pub machine: &'run Machine,
    pub target: Target,
    pub planned: Option<Reached>,
    pub facts: Option<&'run ssh::Observation>,
    pub login: OnceCell<zirbana_ssh::Client>,
    pub runtime: OnceCell<Runtime>,
    pub settled: OnceCell<Observation>,
    pub unrestored: Mutex<Vec<(Address, DeploymentError)>>,
    pub proxies: tokio::sync::Mutex<()>,
}

pub(super) struct Runtime {
    pub connection: zirbana_ssh::Client,
    pub docker: Docker,
    pub daemon: Daemon,
    pub facts: Option<ssh::Observation>,
    pub devices: BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>,
    pub installed: Option<(Destination, Option<String>)>,
    pub builds: Semaphore,
    observed: Observation,
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, planned: Option<Reached>, facts: Option<&'run ssh::Observation>) -> Self {
        let (login, runtime, settled, unrestored, proxies) = Default::default();
        Self { machine, target: Target::default(), planned, facts, login, runtime, settled, unrestored, proxies }
    }

    pub(super) fn facts(&self) -> Option<&ssh::Observation> { self.runtime.get().and_then(|runtime| runtime.facts.as_ref()).or(self.facts) }

    pub(super) fn ready(&self) -> Result<&Runtime, DeploymentError> { self.runtime.get().ok_or_else(|| servers::unsupported(self.machine, "the host is not prepared")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Deploying<'run> {
    pub(super) fn host(&self, name: &Name) -> Result<&'run Host<'run>, DeploymentError> { self.hosts.get(name).ok_or_else(|| DeploymentError::Unplaced { environment: name.clone() }) }

    pub(super) fn provision(&self, name: &Name) -> Option<Provision> { self.plan.inventory()?.machines.get(name)?.provision }

    // --- [CONNECTIONS]

    async fn login(&self, host: &'run Host<'run>, run: &Provisioning<'_>) -> Result<&'run zirbana_ssh::Client, DeploymentError> {
        host.login
            .get_or_try_init(async || {
                let changes = matches!(self.provision(host.machine.id.name()), Some(Provision::Allocate | Provision::Initialize | Provision::Resize));
                match (host.planned.as_ref().filter(|_| !changes), &host.machine.capacity) {
                    (Some(planned), _) => Ok(planned.connection.clone()),
                    (None, Capacity::Ssh(_)) => Err(servers::unsupported(host.machine, "the SSH connection was not resolved")),
                    (None, _) => Box::pin(servers::first_login(&self.connections, host.machine, run)).await,
                }
            })
            .await
    }

    pub(super) async fn forward(&self, name: &Name, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let (host, is_gateway) = (self.host(name)?, self.topology.gateways().any(|gateway| gateway == name));
        let connection = OptionFuture::from(is_gateway.then(|| self.login(host, run))).await.transpose()?;
        Box::pin(self.topology.forward(&host.machine.id, connection, run)).await
    }

    // --- [RUNTIME]

    pub(super) async fn prepare(&self, name: &Name, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let connection = self.login(host, run).await?.clone();
        let trusted = enrolled(host.machine, &run.state(), &connection)?;
        self.reviewed.map_or(Ok(()), |reviewed| reviewed.require_ssh(name, &trusted))?;
        if run.state().contents.hosts.get(name) != Some(&trusted) {
            servers::record_host(self.claim, name, trusted).await?;
        }
        let connection = servers::initialized(host.machine, connection, run).await?;
        let requested = self.placement.runs_on(&host.machine.id).filter(|(placed, _)| placed.gpus.is_some());
        let workloads = GpuWorkloads::from_runs(project, requested);
        let standing = host.planned.as_ref().filter(|planned| planned.connection.host() == connection.host()).and_then(|planned| planned.engine.as_ref());
        let (connection, (docker, daemon, observed), facts) = match standing {
            Some(engine) => (connection, engine.clone(), None),
            None => {
                let (connection, docker, daemon) = crate::machines::engine(connection).await?;
                let (facts, engine) = ssh::observe(&connection, project, &workloads, self.bound).await?;
                self.admits(name, &facts)?;
                let observed = engine.map(|(_, _, observed)| observed).ok_or_else(|| servers::unsupported(host.machine, "Docker stopped answering during preparation"))?;
                (connection, (docker, daemon, observed), Some(facts))
            }
        };
        self.reviewed.map_or(Ok(()), |reviewed| reviewed.require_machine(name, daemon.info.id.as_deref()))?;
        if self.gateway.as_ref() == Some(&host.machine.id) {
            let unrestored = Gateway::new(&docker, project, &host.machine.id).restore_unfinished(self.claim, self.release.identity.revision).await;
            host.unrestored.lock().unwrap_or_else(PoisonError::into_inner).extend(unrestored);
        }
        let observed = if observed.replacing(project).is_empty() {
            observed
        } else {
            docker.recover_replacements(project).await?;
            docker.observe_project(project, self.bound).await?
        };
        let accelerators = facts.as_ref().or(host.facts).and_then(|facts| facts.accelerators.as_ref()?.as_ref().ok());
        let devices = accelerators.map(|held| workloads.claim(name, &held.inventory)).transpose()?.unwrap_or_default();
        let state = self.claim.state();
        let supervised = worker::routes(&host.target.instances, name)?.needs_engine(&state.contents.record) || continuity::schedule::required(self.named, &host.target.instances).is_some();
        let scopes = host.target.engine_scopes(&host.machine.id, &self.placement.resources.daemons, supervised);
        let installed = OptionFuture::from((self.reviewed.is_none() && !scopes.is_empty()).then(async || {
            let destination = destination(&connection.clone().into(), name).await?;
            let version = install_remote(&connection, name, &destination, &self.host.engine, &self.checksums, &scopes).await?;
            Ok::<_, DeploymentError>((destination, version))
        }));
        let installed = installed.await.transpose()?;
        let bridge = project.network();
        let has_bridge = observed.networks.iter().any(|held| held.name.as_ref() == Some(&bridge.name));
        let observed = if has_bridge || self.placement.runs_on(&host.machine.id).next().is_none() {
            observed
        } else {
            docker.ensure_network(&project.namespace, bridge).await?;
            docker.observe_project(project, self.bound).await?
        };
        let retained = crate::ingress::retained_backends(&state)?.remove(name).unwrap_or_default();
        drop(host.settled.set(launching(observed.clone(), retained)));
        let builds = Semaphore::new(daemon.info.ncpu.and_then(|count| usize::try_from(count).ok()).unwrap_or(1).max(1));
        drop(host.runtime.set(Runtime { connection, docker, daemon, facts, devices, installed, builds, observed }));
        Ok(())
    }

    fn admits(&self, name: &Name, facts: &ssh::Observation) -> Result<(), DeploymentError> {
        let (evidence, _) = demand::evidence([(name, facts)], []);
        let (_, admitted) = self.placement.admit(self.operator.document, self.named, &evidence);
        let conflicts = match admitted {
            Ok(()) => Vec::new(),
            Err(PlanError::Conflicts(conflicts)) => {
                let concerns = |conflict: &PlacementConflict| conflict.machine() == Some(name) && !matches!(conflict, PlacementConflict::Unreachable { .. });
                conflicts.into_iter().filter(concerns).map(|conflict| conflict.to_string()).collect()
            }
            Err(error) => return Err(error.into()),
        };
        conflicts.is_empty().ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: conflicts.join(", ") })
    }

    pub(super) fn paths<T>(&self, read: impl FnOnce(&Paths<'_>) -> T) -> T {
        let known = self.hosts.iter().filter(|(_, host)| host.runtime.initialized()).filter_map(|(&name, host)| Some((name, host.facts()?))).collect::<BTreeMap<_, _>>();
        let peers = self.plan.inventory().map_or(&[][..], |inventory| &inventory.peers);
        let (evidence, _) = demand::evidence(known.iter().map(|(&name, &facts)| (name, facts)), peers);
        let (routes, _) = self.placement.admit(self.operator.document, self.named, &evidence);
        let interfaces = known.into_iter().map(|(name, facts)| (name, &facts.connectivity.0)).collect();
        let networks = self.networks.lock().unwrap_or_else(PoisonError::into_inner);
        read(&Paths { environment: self.named, placement: self.placement, routes: &routes, interfaces, attachments: &networks.attachments, peerings: &networks.peerings })
    }

    // --- [SERVICES]

    pub(super) async fn serve(&self, name: &Name, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let runtime = host.ready()?;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| {
            let part = if owner.kind() == Kind::Instance { owner.child(Segment::Runtime) } else { owner.clone() };
            step.settle_part(&part, result.map(|()| Outputs::default()));
        };
        let (services, refused) = self.resolved(host);
        refused.into_iter().filter(|(owner, _)| owner.kind() == Kind::Instance).for_each(|(owner, error)| settled(&owner, Err(error)));
        let connectivity = self.paths(|paths| Connectivity::observe(self.operator.document, paths));
        let prepare = async |taken: &BTreeSet<_>, owners: Option<&BTreeSet<Address>>| {
            let (record, operations) = self.drawn(host, &services, &connectivity, (taken, owners)).await?;
            Ok((record, operations.without_removals()))
        };
        let record = async |instance: &Name, held: &Instance| record_instance(self.claim, instance, held).await;
        start((&runtime.docker, &self.operator.project), self.bound, services.reserved_ports(), prepare, record, settled).await
    }

    fn resolved(&self, host: &'run Host<'run>) -> (Services<'run>, Vec<(Address, DeploymentError)>) {
        Services::resolve(&self.operator.project, &host.target.instances, &self.named.postgres, self.bound, self.captured)
    }

    async fn drawn(
        &self,
        host: &Host<'_>,
        services: &Services<'_>,
        connectivity: &Connectivity,
        (taken, owners): (&BTreeSet<NonZero<u16>>, Option<&BTreeSet<Address>>),
    ) -> Result<(Record, Operations), DeploymentError> {
        let (id, project) = (&host.machine.id, &self.operator.project);
        let Runtime { connection, docker, daemon, observed, .. } = host.ready()?;
        let retained = crate::ingress::retained_backends(&self.claim.state())?.remove(id.name()).unwrap_or_default();
        let scope = ContainerScope { origin: self.paths(|paths| crate::ingress::origin(paths, id))?, routed: &self.routed_containers, retained: Some(&retained) };
        let mut reservations = Vec::new();
        let prepared = async {
            let mut observed = match owners {
                None => observed.clone(),
                Some(_) => docker.observe_project(project, self.bound).await?,
            };
            observed.retain_others = self.reviewed.is_some() || !self.is_complete;
            let (mut record, refused) = services.credentials(self.claim.state().contents.record.clone(), &observed);
            let is_drawn = |instance: &Name| {
                let address = Segment::Instance(instance.clone()).into();
                owners.is_none_or(|owners| owners.contains(&address)) && refused.iter().all(|(owner, _)| *owner != address)
            };
            let mut unavailable = published(&observed.containers);
            unavailable.extend(taken.iter().copied());
            let stored = self.claim.state();
            let local = stored.contents.volumes.iter().filter(|(_, assigned)| *assigned == id.name()).map(|(instance, _)| instance).chain(services.names());
            unavailable.extend(local.filter_map(|instance| record.instances.get(instance)).flat_map(|held| held.ports.values().copied()));
            let mut assigned = BTreeSet::new();
            for (part, port) in services.ports().filter(|(part, _)| is_drawn(part)) {
                let instance = record.instances.entry(part.clone()).or_default();
                if instance.ports.get(&port).is_none_or(|held| taken.contains(held) || !assigned.insert(*held)) {
                    let allocated = loop {
                        let reserved = connection.forward_remote((Ipv4Addr::LOCALHOST, 0).into(), None).await?;
                        let candidate = reserved.port();
                        reservations.push(reserved);
                        if unavailable.insert(candidate) {
                            assigned.insert(candidate);
                            break candidate;
                        }
                    };
                    instance.ports.insert(port, allocated);
                }
            }
            self.claim
                .update(|state| {
                    state.contents.volumes.extend(services.volumes().filter(|volume| is_drawn(volume)).map(|volume| (volume.clone(), id.name().clone())));
                    let drawn = services.names().filter(|part| is_drawn(part)).filter_map(|part| Some((part.clone(), record.instances.get(part)?.clone())));
                    state.contents.record.instances.extend(drawn);
                    Ok::<_, DeploymentError>(())
                })
                .await?;
            let declared = (host.target.containers.as_slice(), Some(scope), connectivity.publications(id));
            let operations = services.changes((&record, refused), (self.host, docker, daemon), declared, observed, ServiceLifetime::Durable, Some(self.images)).await?;
            Ok((record, operations))
        }
        .await;
        let closing = stream::iter(reservations).map(Forward::close).buffered(self.bound.get());
        let unclosed = closing.filter_map(async |answer| answer.err().map(DeploymentError::from)).collect::<Vec<_>>().await;
        DeploymentError::cleaned(prepared, DeploymentError::all(unclosed))
    }

    async fn contents(&self, on: &Name, instance: &Name, retires: bool, settled: impl Fn(&Address, Result<(), DeploymentError>)) -> Result<(), DeploymentError> {
        let host = self.host(on)?;
        let (services, refused) = self.resolved(host);
        refused.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        let apps = self.placement.runs_on(&host.machine.id).map(|(placed, _)| placed.process.app.clone()).collect::<BTreeSet<_>>();
        let scope = (self.release.identity.revision, Some((&apps, &host.machine.id)));
        let services = services.contents(instance);
        let _writing = OptionFuture::from(services.shares_a_proxy().then(|| host.proxies.lock())).await;
        let record = self.claim.state().contents.record.clone();
        let target = (&host.ready()?.docker, &record);
        let failures = seeds::reconcile(&services, target, (self.operator.document, &host.target.instances), scope, retires, self.claim, settled).await?;
        DeploymentError::all(failures.into_iter().map(|(_, error)| error))
    }

    // --- [SUPERVISION]

    pub(super) async fn supervise(&self, name: &Name) -> Result<(), DeploymentError> {
        let host = self.host(name)?;
        let (runtime, state, project) = (host.ready()?, self.claim.state(), &self.operator.project);
        let (record, target) = (&state.contents.record, self.named.id.name());
        let read;
        let home = match &runtime.installed {
            Some((destination, _)) => &destination.home,
            None => {
                read = destination(&runtime.connection.clone().into(), name).await?;
                &read.home
            }
        };
        let mut relays = worker::routes(&host.target.instances, name)?;
        relays.retain((&runtime.docker, project), record, self.bound).await?;
        let relay = runtime.installed.as_ref().and_then(|(_, version)| version.as_deref()).map(|version| relays.daemon(&host.machine.id, record, version)).transpose()?.flatten();
        let desired = self.placement.resources.daemons.iter().cloned().chain(relay).collect::<Vec<_>>();
        let archived = continuity::schedule::required(self.named, &host.target.instances);
        let secrets = &self.operator.held.names;
        let supervising = Box::pin(crate::machines::daemons::deploy((&runtime.connection, home), &self.host.root, project, target, &host.machine.id, &desired, self.bound));
        let scheduling = continuity::schedule::schedule((&runtime.connection, home), (&self.operator.document.backend, target), archived, record, secrets);
        let (supervised, scheduled) = tokio::join!(supervising, scheduling);
        crate::errors::both(supervised, scheduled).map(drop)
    }

    // --- [CONTAINERS]

    pub(super) async fn finish_containers(&self, name: &Name) -> Result<(), DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let docker = &host.ready()?.docker;
        let Some(settled) = host.settled.get() else { return Ok(()) };
        let kept = host.target.containers.iter().map(|container| &container.id).collect();
        let scope = ContainerScope { origin: None, routed: &self.routed_containers, retained: Some(&settled.serving) };
        scope.completed((docker, project), &docker.observe_project(project, self.bound).await?, &kept).await?;
        if !self.has_undeclared(host) {
            return Ok(());
        }
        let connectivity = self.paths(|paths| Connectivity::observe(self.operator.document, paths));
        let (_, operations) = self.drawn(host, &self.resolved(host).0, &connectivity, (&BTreeSet::new(), Some(&BTreeSet::new()))).await?;
        docker.apply_plan(project, operations.removals(), self.bound).await?;
        Ok(())
    }

    pub(super) fn has_undeclared(&self, host: &Host<'_>) -> bool {
        let project = &self.operator.project;
        let instances = host.target.instances.iter().flat_map(|instance| [None, Some(POOLER)].into_iter().filter_map(|role| unit(project, instance.name(), role).ok()));
        let declared = instances.chain(host.target.containers.iter().map(|container| project.container_name(container.id.name()))).collect::<BTreeSet<_>>();
        let observed = host.planned.as_ref().and_then(|planned| planned.engine.as_ref());
        observed.is_some_and(|(_, _, observed)| {
            let ours = observed.containers.iter().filter(|held| project.owns(labels(held)) && [Label::Session, Label::Manager].into_iter().all(|label| labelled(labels(held), label).is_none()));
            ours.filter_map(name_of).any(|name| !declared.contains(name))
        })
    }

    // --- [DATABASES]

    pub(super) async fn database(&self, name: &Name, run: &Provisioning<'_>, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let instance = self.placement.resources.instances.iter().find(|instance| instance.name() == name).ok_or_else(|| PlanError::unrecorded(name))?;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        if let Hosting::Machine { on, .. } = &instance.placed.hosting {
            return step.bounded(Box::pin(self.contents(on.name(), name, false, settled))).await?;
        }
        let change = self.plan.inventory().and_then(|inventory| inventory.managed.get(name)).ok_or_else(|| PlanError::unrecorded(name))?;
        let (endpoint, failed) = Box::pin(crate::hosted::converge(change, instance, &self.operator.accounts, run, self.bound)).await?;
        self.databases.get(name).into_iter().for_each(|cell| drop(cell.set(endpoint.clone())));
        failed.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        Ok(())
    }

    pub(super) async fn release_shares(&self, name: &Name) -> Result<(), DeploymentError> {
        let instance = self.placement.resources.instances.iter().find(|instance| instance.name() == name).ok_or_else(|| PlanError::unrecorded(name))?;
        match (&instance.placed.hosting, self.plan.inventory().and_then(|inventory| inventory.managed.get(name))) {
            (Hosting::Machine { on, .. }, _) => self.contents(on.name(), name, true, |_, _| ()).await,
            (Hosting::Provider(_), Some(change)) => {
                let state = self.claim.state();
                crate::hosted::release_pools(change, name, &crate::hosted::unclaimed(instance, &state), &self.operator.accounts, &state).await
            }
            (Hosting::Provider(_), None) => Ok(()),
        }
    }

    // --- [NETWORKS]

    pub(super) async fn network(&self, target: OperationTarget, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let planned = match &target {
            OperationTarget::VirtualNetwork(name)
            | OperationTarget::Subnet { network: name, .. }
            | OperationTarget::Nat { network: name, .. }
            | OperationTarget::Peering { network: name, .. }
            | OperationTarget::SubnetRouteTable { network: name, .. } => self.plan.inventory().and_then(|inventory| inventory.connectivity.get(name)),
            _ => None,
        };
        let attachments = Box::pin(self.topology.converge(&target, planned, run)).await?;
        let mut networks = self.networks.lock().unwrap_or_else(PoisonError::into_inner);
        networks.attachments.extend(attachments);
        if let OperationTarget::Peering { network, peer } = target {
            networks.peerings.insert((network, peer));
        }
        Ok(())
    }

    pub(super) async fn allocate(&self, name: &Name, run: &Provisioning<'_>) -> Result<(), DeploymentError> {
        let planned = self.plan.inventory().and_then(|inventory| inventory.machines.get(name)?.server.as_ref());
        let attachment = self.networks.lock().unwrap_or_else(PoisonError::into_inner).attachments.get(name).cloned();
        Box::pin(servers::converge(&self.connections, self.host(name)?.machine, (planned, attachment.as_ref()), run)).await
    }
}
