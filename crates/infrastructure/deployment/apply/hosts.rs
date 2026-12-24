use core::net::Ipv4Addr;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::{Mutex, PoisonError};

use bollard::models::DeviceRequest;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use tokio::sync::{OnceCell, Semaphore};
use zirbana::machine::{Capacity, Machine};
use zirbana::names::Name;
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana_docker::containers::ports::published;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Change;
use zirbana_docker::{Daemon, Docker};
use zirbana_placement::PlanError;
use zirbana_placement::errors::PlacementConflict;
use zirbana_placement::services::Hosting;
use zirbana_provisioning::execution::Step;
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
use crate::provisioning::Provisioning;
use crate::record::Record;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::apply_with_ports;
use crate::services::{Services, record_services};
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
    pub reconciled: Mutex<Vec<(Address, DeploymentError)>>,
    pub filled: OnceCell<()>,
    pub retired: OnceCell<()>,
}

pub(super) struct Runtime {
    pub connection: zirbana_ssh::Client,
    pub docker: Docker,
    pub daemon: Daemon,
    pub facts: Option<ssh::Observation>,
    pub devices: BTreeMap<(ProcessReference, core::num::NonZero<usize>), DeviceRequest>,
    pub installed: Option<(Destination, Option<String>)>,
    pub builds: Semaphore,
    observed: Observation,
}

impl<'run> Host<'run> {
    pub(super) fn new(machine: &'run Machine, planned: Option<Reached>, facts: Option<&'run ssh::Observation>) -> Self {
        let (login, runtime, settled, reconciled, filled, retired) = Default::default();
        Self { machine, target: Target::default(), planned, facts, login, runtime, settled, reconciled, filled, retired }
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
            host.reconciled.lock().unwrap_or_else(PoisonError::into_inner).extend(unrestored);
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

    pub(super) async fn serve(&self, name: &Name) -> Result<(), DeploymentError> {
        let (host, project) = (self.host(name)?, &self.operator.project);
        let (id, runtime) = (&host.machine.id, host.ready()?);
        let Runtime { connection, docker, daemon, .. } = runtime;
        let (services, refused) = Services::resolve(project, &host.target.instances, &self.named.postgres, self.bound, self.captured)?;
        let parts = services.names().cloned().collect::<Vec<_>>();
        let (connectivity, origin) = self.paths(|paths| (Connectivity::observe(self.operator.document, paths), crate::ingress::origin(paths, id)));
        let retained = crate::ingress::retained_backends(&self.claim.state())?.remove(name).unwrap_or_default();
        let scope = ContainerScope { origin: origin?, routed: &self.routed_containers, retained: Some(&retained) };
        let (mut initial, mut is_changed) = (Some(runtime.observed.clone()), false);
        let drawing = async |engine: &Docker, guest: &Daemon, taken: &BTreeSet<_>, previous: Record| {
            let mut reservations = Vec::new();
            let prepared = async {
                let mut observed = match initial.take() {
                    Some(observed) => observed,
                    None => engine.observe_project(project, self.bound).await?,
                };
                observed.retain_others = self.reviewed.is_some() || !self.is_complete;
                let mut record = services.credentials(previous, &observed)?;
                let mut unavailable = published(&observed.containers);
                unavailable.extend(taken.iter().copied());
                let stored = self.claim.state();
                let local = stored.contents.volumes.iter().filter(|(_, assigned)| *assigned == name).map(|(instance, _)| instance).chain(&parts);
                unavailable.extend(local.filter_map(|instance| record.instances.get(instance)).flat_map(|held| held.ports.values().copied()));
                let mut assigned = BTreeSet::new();
                for (part, port) in services.ports() {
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
                        state.contents.volumes.extend(services.volumes().map(|volume| (volume.clone(), name.clone())));
                        let drawn = parts.iter().filter_map(|part| Some((part.clone(), record.instances.get(part)?.clone())));
                        state.contents.record.instances.extend(drawn);
                        Ok::<_, DeploymentError>(())
                    })
                    .await?;
                let declared = (host.target.containers.as_slice(), Some(scope), connectivity.publications(id));
                let changes = services.changes(&record, (self.host, engine, guest), declared, observed, ServiceLifetime::Durable, Some(self.images)).await?;
                Ok((record, changes))
            }
            .await;
            let closing = stream::iter(reservations).map(Forward::close).buffered(self.bound.get());
            let unclosed = closing.filter_map(async |answer| answer.err().map(DeploymentError::from)).collect::<Vec<_>>().await;
            let (record, changes) = DeploymentError::cleaned(prepared, DeploymentError::all(unclosed))?;
            is_changed |= changes.plan.steps.iter().any(|step| !matches!(step.change, Change::Keep { update: None, run: None | Some(zirbana_docker::projects::plan::Run::Probe), .. }));
            Ok((record, changes))
        };
        let previous = self.claim.state().contents.record.clone();
        let (record, unapplied) = apply_with_ports((docker, daemon, project), &parts, self.bound, services.reserved_ports(), previous, drawing).await?;
        record_services(self.claim, &parts, &record).await?;
        let (owned, unowned): (Vec<_>, Vec<_>) = unapplied.into_iter().partition(|(owner, _)| owner.is_some());
        DeploymentError::all(unowned.into_iter().map(|(_, error)| error))?;
        let failed = owned.into_iter().filter_map(|(owner, error)| Some((owner?, error))).chain(refused).collect::<Vec<_>>();
        let has_apps = self.placement.runs_on(id).next().is_some();
        let bridge = project.network();
        if has_apps && !runtime.observed.networks.iter().any(|held| held.name.as_ref() == Some(&bridge.name)) {
            docker.ensure_network(&project.namespace, bridge).await?;
            is_changed = true;
        }
        let settled = if is_changed { docker.observe_project(project, self.bound).await? } else { runtime.observed.clone() };
        drop(host.settled.set(launching(settled, retained)));
        host.reconciled.lock().unwrap_or_else(PoisonError::into_inner).extend(failed);
        Ok(())
    }

    async fn contents(&self, host: &Host<'_>, runtime: &Runtime, services: &Services<'_>, retires: bool) -> Result<Vec<(Address, DeploymentError)>, DeploymentError> {
        let apps = self.placement.runs_on(&host.machine.id).map(|(placed, _)| placed.process.app.clone()).collect::<BTreeSet<_>>();
        let scope = (self.release.identity.revision, Some((&apps, &host.machine.id)));
        let record = self.claim.state().contents.record.clone();
        seeds::reconcile(services, (&runtime.docker, &record), (self.operator.document, &host.target.instances), scope, retires, self.claim).await
    }

    async fn fill(&self, on: &Name) -> Result<(), DeploymentError> {
        let host = self.host(on)?;
        let filling = host.filled.get_or_try_init(async || {
            let (services, _) = Services::resolve(&self.operator.project, &host.target.instances, &self.named.postgres, self.bound, self.captured)?;
            let excluded = host.reconciled.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(owner, _)| owner.clone()).collect();
            let services = services.without(&excluded);
            let failed = DeploymentError::contained(self.contents(host, host.ready()?, &services, false).await)?.unwrap_or_else(|error| {
                let reason = Report::new(error).to_string();
                services.names().map(|name| (Segment::Instance(name.clone()).into(), DeploymentError::Reported(reason.clone()))).collect()
            });
            host.reconciled.lock().unwrap_or_else(PoisonError::into_inner).extend(failed);
            Ok(())
        });
        filling.await.copied()
    }

    pub(super) async fn retire_contents(&self, on: &Name) -> Result<(), DeploymentError> {
        let host = self.host(on)?;
        let retired = host.retired.get_or_try_init(async || {
            let (services, _) = Services::resolve(&self.operator.project, &host.target.instances, &self.named.postgres, self.bound, self.captured)?;
            DeploymentError::owned(self.contents(host, host.ready()?, &services, true).await?.into_iter().map(|(owner, error)| (Some(owner), error)))
        });
        retired.await.copied()
    }

    pub(super) fn reconciled(&self, address: &Address) -> Result<(), DeploymentError> {
        let failures = self.hosts.values().flat_map(|host| host.reconciled.lock().unwrap_or_else(PoisonError::into_inner).extract_if(.., |(owner, _)| owner == address).collect::<Vec<_>>());
        DeploymentError::all(failures.map(|(_, error)| error))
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
        let host = self.host(name)?;
        let Some(settled) = host.settled.get() else { return Ok(()) };
        let kept = host.target.containers.iter().map(|container| &container.id).collect();
        let scope = ContainerScope { origin: None, routed: &self.routed_containers, retained: Some(&settled.serving) };
        scope.completed((&host.ready()?.docker, &self.operator.project), settled, &kept).await
    }

    // --- [DATABASES]

    pub(super) async fn database(&self, name: &Name, run: &Provisioning<'_>, step: &Step<'_, Address>) -> Result<(), DeploymentError> {
        let instance = self.placement.resources.instances.iter().find(|instance| instance.name() == name).ok_or_else(|| PlanError::unrecorded(name))?;
        if let Hosting::Machine { on, .. } = &instance.placed.hosting {
            step.bounded(Box::pin(self.fill(on.name()))).await??;
            return self.reconciled(&instance.address());
        }
        let change = self.plan.inventory().and_then(|inventory| inventory.managed.get(name)).ok_or_else(|| PlanError::unrecorded(name))?;
        let endpoint = Box::pin(crate::hosted::converge(change, instance, &self.operator.accounts, run, self.bound)).await?;
        self.databases.get(name).into_iter().for_each(|cell| drop(cell.set(endpoint.clone())));
        Ok(())
    }

    pub(super) async fn release_shares(&self, name: &Name) -> Result<(), DeploymentError> {
        let instance = self.placement.resources.instances.iter().find(|instance| instance.name() == name).ok_or_else(|| PlanError::unrecorded(name))?;
        match (&instance.placed.hosting, self.plan.inventory().and_then(|inventory| inventory.managed.get(name))) {
            (Hosting::Machine { on, .. }, _) => self.retire_contents(on.name()).await,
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
