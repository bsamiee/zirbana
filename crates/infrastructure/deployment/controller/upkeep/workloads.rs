use core::future::ready;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerSummaryStateEnum;
use bollard::query_parameters::ListContainersOptions;
use futures::{
    StreamExt, TryStreamExt,
    future::{join, join4},
    stream,
};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, timeout_at};
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::{Docker, containers::names};
use zirbana_service_manager::{ActiveState, Control, FileKind, ProcessState, ServiceId, ServiceManager, ServiceStatus, supervision::Scope};
use zirbana_ssh::Client;

use super::{Campaign, Target};
use crate::DeploymentError;
use crate::application::workloads;
use crate::containers::volumes::records::RecordedVolume;
use crate::errors::both;
use crate::host::ownership::{ingress_project, owner};
use crate::host::paths::{EngineHome, RESOURCE_PREFIX};
use crate::machines::aliases::Aliases;
use crate::machines::bootstrap::cleanup_name;
use crate::machines::configuration;
use crate::machines::daemons::{manager, service_prefix};
use crate::machines::servers::unsupported;
use crate::network::ingress;
use crate::plan::inventory::ssh;
use crate::state::CONTAINERS;
use crate::state::release::Running;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Workloads {
    containers: BTreeSet<String>,
    daemons: BTreeSet<ServiceId>,
}

#[derive(Deserialize)]
struct Supervised {
    scope: Scope,
    on: Option<Id<{ Kind::Machine }>>,
}

pub(super) struct Host<'run> {
    campaign: &'run Campaign<'run>,
    target: Target<'run>,
    client: Client,
    pub(super) machine: zirbana_machine::Machine,
}

impl<'run> Host<'run> {
    pub(super) async fn open(campaign: &'run Campaign<'run>, target: Target<'run>) -> Result<Self, DeploymentError> {
        let client = campaign.connections.client(target.machine, campaign.state).await?;
        let host_key = campaign.connections.enrolled(target.machine, campaign.state, &client).await?;
        (host_key == target.host_key).ok_or_else(|| unsupported(target.machine, "its SSH host identity changed during maintenance"))?;
        let machine = client.clone().into();
        Ok(Self { campaign, target, client, machine })
    }

    pub(super) fn is_closed(&self) -> bool { self.client.is_closed() }

    fn docker(&self) -> Result<Docker, DeploymentError> { Ok(Docker::connect((&self.client).into())?) }

    async fn services(&self) -> Result<ServiceManager, DeploymentError> { Ok(manager(self.machine.clone(), &self.machine.home().await?)) }

    // --- [ADMISSION]

    pub(super) async fn admit(&self) -> Result<Workloads, DeploymentError> {
        let Campaign { connections, state, .. } = self.campaign;
        let (project, target, name) = (connections.project, self.target.machine, self.target.machine.id.name());
        let store = connections.operator.store().await?;
        let containers = self.restore(&Workloads::default()).await?;
        let docker = self.docker()?;
        let (aliases, occupied, running, units) =
            join4(Aliases::read(connections, state), workloads::running(store, connections.environment.id.name()), docker.api().list_containers(None::<ListContainersOptions>), self.units()).await;
        let aliases = aliases.map_err(|error| error.during("read the servers of other environments"))?;
        aliases.sharing(name, None).map_or(Ok(()), |reason| Err(unsupported(target, reason)))?;
        (!occupied?.contains(name)).ok_or_else(|| unsupported(target, "it has a scheduled or requested workload running"))?;
        let ((daemons, units), running, frontend) = (units?, running?, ingress_project(project));
        let foreign = running
            .iter()
            .filter(|container| frontend.name == project.name || !frontend.owns(container.labels.as_ref()))
            .filter(|container| container.id.as_ref().is_none_or(|id| !containers.contains(id)))
            .map(|container| format!("container {}", names(container).next().or(container.id.as_deref()).unwrap_or("without an ID or name")));
        let interrupted = foreign.chain(units).collect::<BTreeSet<_>>();
        interrupted.is_empty().ok_or_else(|| unsupported(target, format!("its maintenance also interrupts {}", interrupted.iter().format(", "))))?;
        Ok(Workloads { containers, daemons })
    }

    async fn units(&self) -> Result<(BTreeSet<ServiceId>, Vec<String>), DeploymentError> {
        let (services, deployed, prefix) = (self.services().await?, self.deployed().await?, service_prefix(self.campaign.connections.project));
        let listing = async |scope| {
            let cleanup = cleanup_name(EngineHome::new(scope, &services.home));
            let active = match (scope, services.statuses(scope, RESOURCE_PREFIX, BTreeSet::new(), None).await?) {
                (Scope::System, None) => return Err(DeploymentError::Reported("could not read the active system services".to_owned())),
                (Scope::System | Scope::User, listed) => listed.unwrap_or_default().into_iter().filter(|(_, status)| status.needs_stop()),
            };
            let units = active.filter_map(|(name, status)| {
                let id = ServiceId::new(name, scope);
                let is_ours = id.name.strip_prefix(&prefix).is_some_and(|suffix| suffix.parse::<Name>().is_ok());
                let kind = services.loaded(&id, &status).filter(|_| !status.needs_reload && status.active == Some(ActiveState::Active));
                match (kind, status.process) {
                    (Some(FileKind::Timer), _) if id.name == cleanup => None,
                    (Some(FileKind::Service), ProcessState::Running { .. }) if deployed.contains(&id) && status.next.is_none() => Some(Either::Left(id)),
                    (Some(FileKind::Timer | FileKind::Service), ProcessState::NotLoaded | ProcessState::Ended(_)) if is_ours => None,
                    _ => Some(Either::Right(format!("service {id}"))),
                }
            });
            Ok::<_, DeploymentError>(units.collect::<Vec<_>>())
        };
        let (system, user) = join(listing(Scope::System), listing(Scope::User)).await;
        Ok(iter::chain(system?, user?).partition_map(core::convert::identity))
    }

    async fn deployed(&self) -> Result<BTreeSet<ServiceId>, DeploymentError> {
        let Campaign { connections, state, .. } = self.campaign;
        let (target, prefix) = (self.target.machine.id.name(), service_prefix(connections.project));
        let recorded = state.records.iter().filter_map(|(address, record)| {
            let (name, machine) = match address.segments() {
                [Segment::Daemon(name)] if !workloads::recorded(state, address) => (name, None),
                [Segment::Machine(machine), Segment::Daemon(name)] if machine == target => (name, Some(machine)),
                _ => return None,
            };
            let installed = serde_path_to_error::deserialize::<_, Supervised>(&record.current.as_ref()?.work).map(|unit| {
                let is_here = unit.on.as_ref().map(Id::name).or(machine) == Some(target);
                is_here.then(|| ServiceId::new(format!("{prefix}{name}"), unit.scope))
            });
            installed.transpose()
        });
        let recorded = recorded.collect::<Result<BTreeSet<_>, _>>()?;
        let environment = connections.operator.store().await?.environment(connections.environment.id.name());
        let controller = crate::controller::enrolled(&environment, target).await?.then(|| crate::controller::service_id(connections.project));
        Ok(recorded.into_iter().chain(controller).collect())
    }

    // --- [RESTORATION]

    pub(super) async fn restore(&self, interrupted: &Workloads) -> Result<BTreeSet<String>, DeploymentError> {
        let Campaign { connections, claim, state, .. } = self.campaign;
        let (project, target, within) = (connections.project, self.target.machine, self.target.within());
        let deadline = Instant::now() + within;
        let docker = claim.fenced(zirbana_docker::Host::from(&self.client).wait(within).await?);
        let volumes = state.volumes.0.iter().filter(|(point, _)| point.replica.machine.as_ref() == Some(target.id.name()));
        let volumes = volumes.map(|retained| RecordedVolume::of(state, retained));
        let reviewing = stream::iter(volumes).try_for_each(async |volume| volume.confirm(&docker, None).await);
        self.bounded(deadline, "its volumes could not be checked", reviewing).await?;
        let containers = self.containers(&docker, &interrupted.containers, deadline).await;
        let daemons = self.daemons(&interrupted.daemons, deadline).await;
        let (containers, ()) = both(containers, daemons)?;
        self.routes(&docker, deadline.saturating_duration_since(Instant::now())).await?;
        let firewall = configuration::require_firewall(&self.machine, owner(project), state, target);
        self.bounded(Instant::now() + within, "its host firewall could not be read", firewall).await?;
        Ok(containers)
    }

    async fn bounded<T>(&self, deadline: Instant, failure: impl fmt::Display, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
        timeout_at(deadline, work).await.map_err(|_| unsupported(self.target.machine, format!("{failure} in time")))?
    }

    async fn containers(&self, docker: &Docker, interrupted: &BTreeSet<String>, deadline: Instant) -> Result<BTreeSet<String>, DeploymentError> {
        let Campaign { connections, state, .. } = self.campaign;
        let (project, target) = (connections.project, self.target.machine);
        let (listed, publications) = (docker.project_containers(project).await?, ingress::recorded_publications(state)?);
        let current = ssh::current(project, &listed).filter_map(|(identity, container)| Some((container.id.as_deref()?, (identity, container)))).collect::<BTreeMap<_, _>>();
        let proxy = match publications.iter().find(|(_, publication)| publication.gateway == target.id && !publication.is_empty()) {
            Some(_) => Some(ingress::retained_proxy(docker, project).await?.ok_or_else(|| unsupported(target, "the recorded ingress proxy is absent"))?),
            None => None,
        };
        let proxy_id = proxy.as_ref().map(|(proxy, _)| proxy.host.id.as_str());
        let tunnels = state.standing().filter(|address| proxy.is_some() && address.kind() == Kind::Tunnel).filter_map(|address| state.held(address).transpose());
        let connectors = tunnels.map_ok(|tunnel| ingress::edge::connector_name(project, &tunnel.identity.id)).collect::<Result<BTreeSet<_>, _>>()?;
        let connectors = current.iter().filter(|(id, (identity, container))| {
            let is_active = container.state == Some(ContainerSummaryStateEnum::RUNNING) || interrupted.contains(**id);
            is_active && connectors.contains(*identity)
        });
        let recorded = self.recorded(&publications)?;
        let expected = recorded.iter().map(String::as_str).chain(connectors.map(|(id, _)| *id)).filter(|id| Some(*id) != proxy_id).collect::<BTreeSet<_>>();
        let starting = stream::iter(expected).map(async |id| {
            let started = async {
                let changed = || unsupported(target, format!("recorded container {id} is no longer the current workload"));
                let (_, container) = current.get(id).ok_or_else(changed)?;
                if interrupted.contains(id) && matches!(container.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::EXITED)) {
                    docker.launch(id).await?;
                }
                docker.wait_ready_as_recorded(project, &docker.container(id).await?.ok_or_else(changed)?).await?;
                Ok(id.to_owned())
            };
            self.bounded(deadline, format_args!("container {id} did not become ready"), started).await
        });
        let outcomes = starting.buffer_unordered(connections.operator.parallel.get()).collect::<Vec<_>>().await;
        let proxied = async {
            match proxy {
                Some((proxy, true)) => {
                    interrupted.contains(&proxy.host.id).ok_or_else(|| unsupported(target, "the current ingress proxy was already stopped before maintenance"))?;
                    docker.launch(&proxy.host.id).await?;
                    Ok(Some(proxy.host.id))
                }
                Some((proxy, false)) => Ok(Some(proxy.host.id)),
                None => Ok(None),
            }
        };
        let (started, failures): (BTreeSet<_>, Vec<_>) = outcomes.into_iter().chain(proxied.await.transpose()).partition_result();
        DeploymentError::all(failures).map(|()| started)
    }

    fn recorded(&self, publications: &[(Address, ingress::Publication)]) -> Result<BTreeSet<String>, DeploymentError> {
        let (state, name) = (self.campaign.state, self.target.machine.id.name());
        let outputs = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_)] | [Segment::Instance(_), Segment::Runtime]));
        let resources = outputs.filter_map(|(_, record)| record.outputs()?.values.get(CONTAINERS)?.get(name.as_ref())?.as_object());
        let resources = resources.flat_map(serde_json::Map::values).filter_map(serde_json::Value::as_str);
        let releases = state.apps().filter_map(|(_, record)| Running::read(record.current.as_ref()?).transpose()).collect::<Result<Vec<_>, _>>()?;
        let apps = releases.iter().flat_map(|release| release.on(name));
        let backends = publications.iter().filter_map(|(_, publication)| publication.backends.get(name)).flatten().map(String::as_str);
        Ok(resources.chain(apps).chain(backends).map(str::to_owned).collect())
    }

    async fn daemons(&self, interrupted: &BTreeSet<ServiceId>, deadline: Instant) -> Result<(), DeploymentError> {
        let Campaign { connections, claim, .. } = self.campaign;
        let (services, target) = (self.services().await?, self.target.machine);
        let returning = interrupted & &self.deployed().await?;
        let starting = stream::iter(&returning).map(async |id| {
            let is_installed = |status: &ServiceStatus| status.next.is_none() && !status.needs_reload && services.loaded(id, status) == Some(FileKind::Service);
            let observe = async || {
                let status = services.status(id.scope, &id.name).await?.filter(is_installed);
                status.ok_or_else(|| unsupported(target, format!("recorded service {id} is not loaded from its installed file")))
            };
            let resumed = async {
                let status = match observe().await? {
                    status if status.active == Some(ActiveState::Active) => status,
                    _ => {
                        services.control_with(id, Control::Start, async || claim.require_current().await.map_err(DeploymentError::from)).await?;
                        observe().await?
                    }
                };
                let is_running = matches!((status.active, status.process), (Some(ActiveState::Active), ProcessState::Running { .. }));
                is_running.ok_or_else(|| unsupported(target, format!("recorded service {id} did not resume")))
            };
            self.bounded(deadline, format_args!("service {id} did not resume"), resumed).await.err()
        });
        DeploymentError::all(starting.buffer_unordered(connections.operator.parallel.get()).filter_map(ready).collect::<Vec<_>>().await)
    }

    async fn routes(&self, docker: &Docker, within: Duration) -> Result<(), DeploymentError> {
        let Campaign { connections, claim, state, .. } = self.campaign;
        let target = self.target.machine;
        let applied = state.declared.as_deref().ok_or_else(|| unsupported(target, "its applied environment is missing"))?;
        let jump = |machine: &&Machine| applied.machines.iter().find(|jump| machine.connection.jump.as_ref() == Some(&jump.id));
        let affected = applied.machines.iter().filter(|machine| iter::successors(Some(*machine), jump).any(|hop| hop.id == target.id));
        let affected = affected.map(|machine| machine.id.name()).collect::<BTreeSet<_>>();
        let is_affected = |publication: &ingress::Publication| {
            let is_reached = affected.contains(publication.gateway.name()) || publication.backends.keys().any(|machine| affected.contains(machine));
            is_reached && !publication.is_empty()
        };
        let recorded = ingress::recorded_publications(state)?;
        let unfinished = ingress::publications(state)?.into_iter().find(|publication| is_affected(&publication.1) && !recorded.contains(publication));
        unfinished.map_or(Ok(()), |(address, _)| Err(unsupported(target, format!("it serves an unfinished route publication for {address}"))))?;
        let gateways = recorded.into_iter().map(|(_, publication)| publication).filter(is_affected).map(|publication| publication.gateway).collect::<BTreeSet<_>>();
        let recovering = stream::iter(gateways).map(async |gateway| {
            let recovered = async {
                let machine = connections.environment.machines.iter().find(|machine| machine.id == gateway).ok_or_else(|| DeploymentError::Unplanned { name: gateway.name().clone() })?;
                let proxy = match machine {
                    machine if machine.id == target.id => docker.clone(),
                    machine => {
                        let remote = Target::recorded(state, machine).ok_or_else(|| unsupported(machine, "its route gateway no longer matches its applied connection or capacity"))?;
                        claim.fenced(Host::open(self.campaign, remote).await?.docker()?)
                    }
                };
                ingress::recover(&proxy, connections.project, gateway.name(), state, within).await
            };
            recovered.await.err().map(|error: DeploymentError| error.at(Segment::Machine(gateway.name().clone())))
        });
        DeploymentError::all(recovering.buffer_unordered(connections.operator.parallel.get()).filter_map(ready).collect::<Vec<_>>().await)
    }
}
