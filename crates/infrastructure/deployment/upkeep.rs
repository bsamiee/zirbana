use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::models::{ContainerStateStatusEnum, ContainerSummaryStateEnum};
use bollard::query_parameters::ListContainersOptions;
use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join_all},
    stream,
};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Id, Kind, Segment};
use zirbana_docker::{
    Docker, Project,
    containers::{is_running, labels, name_of, names},
};
use zirbana_machine::mounts::Directory;
use zirbana_machine::{firewall, maintenance::Update};
use zirbana_service_manager::{ActiveState, FileKind, ProcessState, ServiceId};
use zirbana_ssh::Client;
use zirbana_state::{Scope, StateFailure};

use crate::DeploymentError;
use crate::host::paths::{EngineHome, RESOURCE_PREFIX};
use crate::host::{Host, Run};
use crate::ingress;
use crate::inventory::ssh;
use crate::machines::daemons::{manager, service_prefix};
use crate::machines::{
    connections::{Connections, peers},
    servers::unsupported,
};
use crate::operator::Operator;
use crate::ownership::{WorkloadLabel, ingress_project, labelled};
use crate::release::Running;
use crate::state::{Claim, ClaimStore, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod configuration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaintenanceReport {
    pub environment: Name,
    pub window: Option<Window>,
    pub open: bool,
    pub hosts: Vec<Maintained>,
    pub pending: Option<Id<{ Kind::Machine }>>,
    pub deferred: BTreeMap<Name, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Window {
    #[schemars(with = "String")]
    pub opens: Timestamp,
    #[schemars(with = "String")]
    pub closes: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Maintained {
    pub machine: Id<{ Kind::Machine }>,
    pub rebooted: bool,
    #[schemars(with = "String")]
    pub completed: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Progress {
    window: Window,
    done: BTreeMap<Name, Completed>,
    active: Option<HostUpdate>,
}

impl Progress {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, StateFailure> {
        let done = crate::state::renames::remap(self.done, |_, host| {
            let machine = host.outcome.machine.renamed(renames);
            Ok((machine.name().clone(), Completed { outcome: Maintained { machine, ..host.outcome }, ..host }))
        })?;
        let active = self.active.map(|host| HostUpdate { machine: host.machine.renamed(renames), ..host });
        Ok(Self { done, active, ..self })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Completed {
    host: String,
    outcome: Maintained,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HostUpdate {
    machine: Id<{ Kind::Machine }>,
    host: String,
    attempt: Uuid,
    boot: Uuid,
    kernel: String,
    expected_kernel: Option<String>,
    workloads: BTreeSet<String>,
    daemons: Vec<ServiceId>,
    stage: Stage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Stage {
    Updating,
    PendingReboot(Uuid),
    Waiting(Uuid),
    Rebooting(Uuid, Timestamp),
    Restoring,
}

struct Campaign<'run> {
    named: &'run Environment,
    project: &'run Project,
    connections: Connections<'run>,
    claim: &'run Claim,
    store: &'run ClaimStore,
    bound: NonZero<usize>,
    follow: bool,
}

impl Campaign<'_> {
    fn window(&self) -> Option<Window> { window(self.named) }

    async fn save(&self, progress: &Progress) -> Result<(), DeploymentError> {
        self.claim
            .update(|state| {
                state.upkeep = Some(Box::new(progress.clone()));
                Ok(())
            })
            .await
    }

    async fn admitted(&self, target: &Machine, connection: &Client, held: &mut HostUpdate) -> Result<bool, DeploymentError> {
        let machine = zirbana_machine::Machine::from(connection.clone());
        let docker = Docker::connect(zirbana_docker::Host::from(connection))?;
        let name = self.named.id.name();
        let (peers, busy, containers, services) =
            tokio::join!(peers(self.store, name, self.bound), crate::workloads::running(self.store, name), docker.api().list_containers(None::<ListContainersOptions>), self.daemons(&machine),);
        let peers = peers.map_err(|error| Report::new(error).to_string());
        self.connections.shared(&self.claim.state(), peers.as_deref(), target, &held.host, None).map_or(Ok(()), |reason| Err(unsupported(target, reason)))?;
        (!busy?.contains(target.id.name())).ok_or_else(|| unsupported(target, "it has a scheduled or requested workload running"))?;
        let frontend = ingress_project(self.project);
        let active = containers?
            .into_iter()
            .filter(|container| container.id.as_ref().is_none_or(|id| !held.workloads.contains(id)))
            .filter(|container| frontend.name == self.project.name || !frontend.owns(container.labels.as_ref()))
            .map(|container| format!("container {}", names(&container).next().or(container.id.as_deref()).unwrap_or("without an ID or name")));
        let (daemons, foreign) = services?;
        let interrupted = foreign.into_iter().chain(active).collect::<BTreeSet<_>>();
        interrupted.is_empty().ok_or_else(|| unsupported(target, format!("its maintenance also interrupts {}", interrupted.iter().format(", "))))?;
        held.daemons = daemons;
        self.claim.require_current().await?;
        Ok(self.window().is_some())
    }

    async fn daemons(&self, machine: &zirbana_machine::Machine) -> Result<(Vec<ServiceId>, Vec<String>), DeploymentError> {
        let home = machine.home().await?;
        let services = manager(machine.clone(), &home);
        let prefix = service_prefix(self.project);
        let controller = crate::controller::service_id(self.project);
        let scopes = zirbana_service_manager::supervision::Scope::ALL.into_iter().map(async |scope| {
            let cleanup = crate::machines::bootstrap::cleanup_name(EngineHome::new(scope, &home));
            let listed = services.statuses(scope, RESOURCE_PREFIX, BTreeSet::new(), None).await?;
            let listed = match (scope, listed) {
                (zirbana_service_manager::supervision::Scope::System, None) => return Err(DeploymentError::Reported("could not read the active system services".to_owned())),
                (_, listed) => listed.unwrap_or_default(),
            };
            let active = listed.into_iter().filter(|(name, status)| name != &cleanup && status.is_active()).filter_map(|(name, status)| {
                let id = ServiceId::new(name, scope);
                let fragment = status.fragment.as_ref().filter(|_| id.name.starts_with(&prefix) || id == controller);
                let kind = fragment.and_then(|path| services.owned_paths(&id).remove(path));
                match (kind, status.process) {
                    (Some(FileKind::Service), ProcessState::Running { .. }) if status.next.is_none() => Some(itertools::Either::Left(id)),
                    (Some(FileKind::Timer | FileKind::Service), process) if !matches!(process, ProcessState::Running { .. }) => None,
                    _ => Some(itertools::Either::Right(format!("service {id}"))),
                }
            });
            Ok::<_, DeploymentError>(active.collect::<Vec<_>>())
        });
        Ok(join_all(scopes).await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().partition_map(core::convert::identity))
    }

    async fn hosts(&self, progress: &mut Progress, deferred: &mut BTreeMap<Name, String>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let reachable = self.named.machines.iter().filter(|machine| machine.reach() != Reach::Priced);
        let ready = reachable
            .filter_map(|machine| {
                let name = machine.id.name();
                let recorded = state.declared.as_ref().and_then(|named| named.machines.iter().find(|old| old.id == machine.id));
                let enrolled = recorded.filter(|old| old.capacity == machine.capacity && old.connection == machine.connection && old.origin == machine.origin);
                match enrolled.and_then(|_| state.hosts.get(name)) {
                    Some(host) => Some((name, (machine, host))),
                    None => {
                        deferred.insert(name.clone(), "maintenance needs a recorded host with its current connection and capacity".to_owned());
                        None
                    }
                }
            })
            .collect::<BTreeMap<_, _>>();
        let active = progress
            .active
            .as_ref()
            .map(|held| {
                let name = held.machine.name();
                ready
                    .get(name)
                    .filter(|(_, host)| **host == held.host)
                    .map(|_| name.clone())
                    .ok_or_else(|| DeploymentError::Unsupported { target: name.clone(), reason: "the host of a pending maintenance operation no longer matches its recorded identity".to_owned() })
            })
            .transpose()?;
        let opened = self.window();
        let previous = (progress.window, progress.done.len());
        progress.window = opened.unwrap_or(progress.window);
        progress.done.retain(|name, done| ready.get(name).is_some_and(|(_, host)| **host == done.host));
        if previous != (progress.window, progress.done.len()) {
            self.save(progress).await?;
        }
        let scheduled = ready
            .into_iter()
            .filter_map(|(name, task)| {
                let pending = active.as_ref() == Some(name);
                let last = progress.done.get(name).map(|held| held.outcome.completed);
                let due = opened.is_some_and(|window| last.is_none_or(|time| time < window.opens));
                (pending || due).then_some((!pending, last, task))
            })
            .sorted_by_key(|&(new, last, _)| (new, last));
        let mut failures = Vec::new();
        for (new, _, (target, host)) in scheduled {
            if new && opened != self.window() {
                break;
            }
            let name = target.id.name();
            match self.maintain(&state, target, host, progress).await {
                Ok(Some(completed)) => {
                    progress.done.insert(name.clone(), completed);
                    progress.active = None;
                    self.save(progress).await?;
                }
                Ok(None) => break,
                Err(error) => {
                    deferred.insert(name.clone(), Report::new(&error).to_string());
                    failures.push(error.at(Segment::Machine(name.clone())));
                    if progress.active.is_some() {
                        break;
                    }
                }
            }
        }
        DeploymentError::all(failures)
    }

    async fn maintain(&self, state: &Snapshot, target: &Machine, host: &str, progress: &mut Progress) -> Result<Option<Completed>, DeploymentError> {
        let mut connection = None;
        let mut held = match &progress.active {
            Some(held) => held.clone(),
            None => {
                let open = self.connections.client(target, state).await?;
                let system = zirbana_machine::Machine::from(open.clone()).maintenance_system().await?;
                connection = Some(open);
                HostUpdate {
                    machine: target.id.clone(),
                    host: host.to_owned(),
                    attempt: Uuid::new_v4(),
                    boot: system.boot,
                    kernel: system.kernel_packages,
                    expected_kernel: None,
                    workloads: BTreeSet::new(),
                    daemons: Vec::new(),
                    stage: Stage::Updating,
                }
            }
        };
        let unit = format!("upkeep-{}.service", held.attempt.simple());
        let within = crate::changes::operation_timeout(&(&target.id).into());
        let mut began = Instant::now();
        loop {
            let opened = match &connection {
                Some(open) if !open.is_closed() => Ok(open.clone()),
                _ => self.connections.client(target, state).await,
            };
            let received = async {
                let open = opened?;
                let machine = zirbana_machine::Machine::from(open.clone());
                (self.connections.enrolled(target, state, &open).await? == held.host).ok_or_else(|| unsupported(target, "its SSH host identity changed during maintenance"))?;
                let boot = machine.boot().await?;
                Ok::<_, DeploymentError>((open, machine, boot))
            };
            let (open, machine, boot) = match received.await {
                Ok(found) => found,
                Err(error) if matches!(held.stage, Stage::Rebooting(..) | Stage::Restoring) && began.elapsed() < within => {
                    tracing::debug!(%error, machine = %target.id, "waiting for its connection after upkeep");
                    if !self.follow {
                        return Ok(None);
                    }
                    connection = None;
                    sleep(Duration::from_secs(5)).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            connection = Some(open.clone());
            let rebooted = boot != held.boot;
            let next_stage = match held.stage {
                Stage::Updating => match OptionFuture::from(progress.active.as_ref().map(|_| machine.update_progress(&unit))).await.transpose()?.unwrap_or(Update::Absent) {
                    Update::Absent => {
                        let ready = async {
                            held.workloads = self.settle(state, target, &open, &held, within).await?;
                            self.admitted(target, &open, &mut held).await
                        }
                        .await;
                        match ready {
                            Ok(true) => {
                                progress.active = Some(held.clone());
                                self.save(progress).await?;
                                self.claim.require_current().await?;
                                if self.window().is_none() {
                                    progress.active = None;
                                    self.save(progress).await?;
                                    return Ok(None);
                                }
                                machine.start_updates(&unit).await?;
                                tracing::info!(machine = %target.id, "started security and Docker updates");
                                if !self.follow {
                                    return Ok(None);
                                }
                                sleep(Duration::from_secs(2)).await;
                                continue;
                            }
                            later => {
                                if progress.active.is_some() && (!rebooted || later.is_ok()) {
                                    progress.active = None;
                                    self.save(progress).await?;
                                }
                                return later.map(|_| None);
                            }
                        }
                    }
                    Update::Running if !self.follow || began.elapsed() >= within => return Ok(None),
                    Update::Running => {
                        sleep(Duration::from_secs(5)).await;
                        continue;
                    }
                    Update::Failed(reason) => {
                        let failed = unsupported(target, format!("its update unit `{unit}` ended with {reason}. Its output is in journalctl -u {unit}"));
                        self.claim.require_current().await?;
                        let reset = machine.reset_updates(&unit).await.map_err(DeploymentError::from);
                        let restored = self.settle(state, target, &open, &held, within).await.map(drop);
                        return DeploymentError::cleaned(Err(failed), DeploymentError::cleaned(restored, reset));
                    }
                    Update::Finished => {
                        let system = machine.maintenance_system().await?;
                        held.expected_kernel = system.default_kernel;
                        if system.reboot_required || !rebooted && system.kernel_packages != held.kernel { Stage::PendingReboot(system.boot) } else { Stage::Restoring }
                    }
                },
                Stage::PendingReboot(prior) | Stage::Waiting(prior) | Stage::Rebooting(prior, _) if boot != prior => Stage::Restoring,
                Stage::Waiting(_) if self.window().is_none() => return Ok(None),
                Stage::PendingReboot(_) | Stage::Waiting(_) => {
                    if matches!(held.stage, Stage::Waiting(_)) {
                        held.workloads.clear();
                        held.daemons.clear();
                    }
                    held.workloads = self.settle(state, target, &open, &held, within).await?;
                    match self.admitted(target, &open, &mut held).await {
                        Ok(true) => Stage::Rebooting(boot, Timestamp::now()),
                        deferred => {
                            progress.active = Some(HostUpdate { stage: Stage::Waiting(boot), ..held });
                            self.save(progress).await?;
                            return deferred.map(|_| None);
                        }
                    }
                }
                Stage::Rebooting(_, requested) if began.elapsed() >= within => return Err(unsupported(target, format!("the reboot requested at {requested} has not finished"))),
                Stage::Rebooting(_, requested) if Timestamp::now().duration_since(requested) >= jiff::SignedDuration::from_mins(1) => Stage::PendingReboot(boot),
                Stage::Rebooting(..) if !self.follow => return Ok(None),
                Stage::Rebooting(..) => {
                    sleep(Duration::from_secs(5)).await;
                    continue;
                }
                Stage::Restoring => {
                    self.settle(state, target, &open, &held, within).await?;
                    if rebooted && let Some(expected) = &held.expected_kernel {
                        let current = machine.maintenance_system().await?.kernel;
                        (current == *expected).then_some(()).ok_or_else(|| unsupported(target, format!("it booted kernel {current} where its boot configuration selected {expected}")))?;
                    }
                    let outcome = Maintained { machine: held.machine, rebooted, completed: Timestamp::now() };
                    return Ok(Some(Completed { host: held.host, outcome }));
                }
            };
            let after_updates = matches!(held.stage, Stage::Updating);
            held.stage = next_stage;
            progress.active = Some(held.clone());
            self.save(progress).await?;
            if after_updates {
                self.claim.require_current().await?;
                machine.end_updates(&unit).await?;
                began = Instant::now();
            }
            if let Stage::Rebooting(prior, _) = next_stage
                && self.window().is_some()
            {
                self.claim.require_current().await?;
                machine.reboot(prior).await?;
                tracing::info!(machine = %target.id, "reboot requested");
                if !self.follow {
                    return Ok(None);
                }
                sleep(Duration::from_secs(5)).await;
                connection = None;
            }
        }
    }

    async fn settle(&self, state: &Snapshot, target: &Machine, connection: &Client, held: &HostUpdate, within: Duration) -> Result<BTreeSet<String>, DeploymentError> {
        let docker = self.claim.fenced(Docker::connect(zirbana_docker::Host::from(connection))?);
        let ready = async {
            loop {
                match docker.daemon().await {
                    Ok(_) => break,
                    Err(_) => sleep(Duration::from_secs(2)).await,
                }
            }
            let machine = zirbana_machine::Machine::from(connection.clone());
            let volumes = state.volumes.0.iter().filter_map(|(point, retained)| {
                let backing = retained.backing.as_ref()?;
                (point.replica.machine.as_ref() == Some(target.id.name())).then_some(backing)
            });
            for backing in volumes {
                crate::storage::volume_directory(state, &machine, &backing.disk, &backing.directory, Directory::Read).await?;
            }
            let workloads = self.workloads(&docker, state, target, &held.workloads).await?;
            let services = manager(machine.clone(), &machine.home().await?);
            let daemons = stream::iter(&held.daemons).map(async |id| {
                let status = services.status(id.scope, &id.name).await?;
                let path = status.as_ref().and_then(|status| status.fragment.as_ref());
                path.is_some_and(|path| services.owned_paths(id).contains_key(path))
                    .then_some(())
                    .ok_or_else(|| unsupported(target, format!("recorded service {id} is not loaded from its installed file")))?;
                if status.is_some_and(|status| status.active != Some(ActiveState::Active)) {
                    self.claim.require_current().await?;
                    services.resume(id).await?;
                }
                Ok::<_, DeploymentError>(())
            });
            daemons.buffer_unordered(self.bound.get()).try_collect::<()>().await?;
            self.routes(state, target, &docker, within).await?;
            let address = crate::changes::machine_address(target.id.name(), Some(Segment::Runtime));
            let applied = state.output::<firewall::Firewall>(&address, configuration::FIREWALL)?;
            if applied.is_some() || state.declared.iter().flat_map(|named| &named.machines).any(|host| host.id == target.id && host.upkeep.firewall) {
                let policy = firewall::observe(&machine, crate::ownership::owner(self.project)).await?;
                let active = policy.live?.is_some_and(|rules| rules.matches == Some(true));
                let recorded = applied.is_none_or(|entry| policy.policy.contains(&entry));
                (recorded && policy.boot_unit? && policy.persistent_rules && active)
                    .ok_or_else(|| unsupported(target, "its installed firewall rules, boot service or active rules differ from the applied policy"))?;
            }
            Ok(workloads)
        };
        tokio::time::timeout(within, ready).await.map_err(|_| unsupported(target, "Docker and its workloads did not return after maintenance"))?
    }

    async fn routes(&self, state: &Snapshot, target: &Machine, docker: &Docker, within: Duration) -> Result<(), DeploymentError> {
        let affected = self
            .named
            .machines
            .iter()
            .filter(|&host| {
                let via = |connected: &&Machine| self.named.machines.iter().find(|jump| connected.connection.jump.as_ref() == Some(&jump.id));
                core::iter::successors(Some(host), via).any(|host| host.id == target.id)
            })
            .map(|host| host.id.name())
            .collect::<BTreeSet<_>>();
        let touches = |route: &ingress::Publication| !route.is_empty() && (affected.contains(route.gateway.name()) || route.backends.keys().any(|on| affected.contains(on)));
        let recorded = ingress::recorded_publications(state)?;
        let unsettled = ingress::publications(state)?.into_iter().find(|held| touches(&held.1) && !recorded.contains(held));
        if let Some((owner, _)) = unsettled {
            return Err(unsupported(target, format!("it serves an unfinished route publication for {owner}")));
        }
        let gateways = recorded.into_iter().map(|(_, route)| route).filter(touches).map(|route| route.gateway).collect::<BTreeSet<_>>();
        let recovering = stream::iter(gateways).map(async |gateway| {
            let gateway = self.named.machines.iter().find(|host| host.id == gateway).ok_or_else(|| DeploymentError::Unplanned { name: gateway.name().clone() })?;
            let proxy = match (gateway.id == target.id).then_some(docker) {
                Some(opened) => opened.clone(),
                None => self.claim.fenced(self.connections.docker(gateway, state).await?),
            };
            ingress::recover_host_routes(&proxy, self.project, gateway, state, within).await.map_err(|error| error.at(Segment::Machine(gateway.id.name().clone())))
        });
        DeploymentError::all(recovering.buffer_unordered(self.bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }

    async fn workloads(&self, docker: &Docker, state: &Snapshot, target: &Machine, resume: &BTreeSet<String>) -> Result<BTreeSet<String>, DeploymentError> {
        let containers = docker.project_containers(self.project).await?;
        let current = ssh::current(self.project, &containers).filter_map(|(name, held)| Some((held.id.as_deref()?, name))).collect::<BTreeMap<_, _>>();
        let releases = state.apps().filter_map(|(_, record)| record.standing.as_ref()).filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
        let apps = releases.iter().flat_map(|release| release.on(target.id.name()).map(str::to_owned));
        let routes = ingress::recorded_publications(state)?;
        let served = routes.iter().filter_map(|(_, route)| route.backends.get(target.id.name())).flatten().cloned();
        let installed = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_)] | [Segment::Instance(_), Segment::Runtime]));
        let installed = installed
            .filter_map(|(_, record)| record.outputs()?.values.get(crate::state::CONTAINERS)?.get(target.id.name().as_ref())?.as_object())
            .flat_map(serde_json::Map::values)
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned);
        let ingress = routes.iter().any(|(_, held)| held.gateway == target.id && !held.is_empty());
        let proxy = OptionFuture::from(ingress.then_some(async { ingress::retained_proxy(docker, self.project).await?.ok_or_else(|| unsupported(target, "the recorded ingress proxy is absent")) }))
            .await
            .transpose()?;
        let proxy_id = proxy.as_ref().map(|(proxy, _)| proxy.host.container.as_str());
        let connectors = containers
            .iter()
            .filter(|held| self.project.runs_currently(held) && labelled(held.labels.as_ref(), WorkloadLabel::Ingress).is_some())
            .filter(|held| matches!(held.state, Some(ContainerSummaryStateEnum::RUNNING)))
            .filter_map(|held| held.id.clone());
        let previously_active = resume.iter().cloned();
        let selected = installed.chain(apps).chain(served).chain(connectors).chain(previously_active).filter(|id| Some(id.as_str()) != proxy_id).collect::<BTreeSet<_>>();
        let unmanaged = containers.iter().find(|held| {
            matches!(held.state, Some(ContainerSummaryStateEnum::RUNNING | ContainerSummaryStateEnum::PAUSED | ContainerSummaryStateEnum::RESTARTING))
                && held.id.as_deref().is_none_or(|id| Some(id) != proxy_id && !selected.contains(id))
        });
        if let Some(held) = unmanaged {
            let name = names(held).next().or(held.id.as_deref()).unwrap_or("without an ID or name");
            return Err(unsupported(target, format!("container {name} has no completed deployment record")));
        }
        let restoring = stream::iter(selected).map(async |id| {
            let changed = || unsupported(target, format!("recorded container {id} is no longer the current workload"));
            let name = current.get(id.as_str()).ok_or_else(changed)?;
            let held = docker.container(&id).await?.filter(|held| self.project.owns(labels(held)) && name_of(held) == Some(name.as_ref())).ok_or_else(changed)?;
            let stopped = matches!(held.state.as_ref().and_then(|process| process.status.as_ref()), Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::EXITED));
            if stopped && !is_running(&held) && resume.contains(&id) {
                docker.launch(&id).await?;
            }
            docker.wait_ready_as_recorded(self.project, &held).await?;
            Ok::<_, DeploymentError>(id)
        });
        let mut active = restoring.buffer_unordered(self.bound.get()).try_collect::<BTreeSet<_>>().await?;
        if let Some((proxy, stopped)) = proxy {
            let id = proxy.host.container;
            if stopped {
                resume.contains(&id).then_some(()).ok_or_else(|| unsupported(target, "the current ingress proxy was already stopped before maintenance"))?;
                docker.launch(&id).await?;
            }
            active.insert(id);
        }
        Ok(active)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unavailable(state: &Snapshot) -> Option<&Name> {
    let active = state.upkeep.as_ref()?.active.as_ref()?;
    (!matches!(active.stage, Stage::Waiting(_)) && state.hosts.get(active.machine.name()) == Some(&active.host)).then(|| active.machine.name())
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let (_, failure) = maintain(run, document, environment, host, false).await?;
    failure.map_or(Ok(()), Err)
}

pub(crate) async fn maintain(run: &Run, document: &Document, environment: &Name, host: &Host, follow: bool) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
    let named = document.environments.iter().find(|named| named.id.name() == environment).ok_or_else(|| DeploymentError::Unplanned { name: environment.clone() })?;
    let report = |progress: Option<&Progress>, deferred| {
        let open = window(named);
        let window = open.or_else(|| progress.map(|progress| progress.window));
        let hosts = progress.into_iter().flat_map(|progress| progress.done.values().map(|held| &held.outcome));
        MaintenanceReport {
            environment: environment.clone(),
            window,
            open: open.is_some(),
            hosts: hosts.filter(|outcome| window.is_some_and(|window| outcome.completed >= window.opens)).cloned().collect(),
            pending: progress.and_then(|progress| progress.active.as_ref().map(|held| held.machine.clone())),
            deferred,
        }
    };
    let operator = Operator::connecting(run, document, Some(named), host);
    let current = window(named);
    if !follow || current.is_none() {
        let earlier = operator.state().await?;
        let progress = earlier.upkeep.as_deref();
        let due = |machine: &Machine| {
            let identity = earlier.hosts.get(machine.id.name());
            identity
                .zip(current)
                .is_some_and(|(identity, window)| progress.and_then(|log| log.done.get(machine.id.name())).is_none_or(|done| done.outcome.completed < window.opens || *identity != done.host))
        };
        let pending = match progress.and_then(|log| log.active.as_ref()) {
            Some(HostUpdate { stage: Stage::Waiting(_), .. }) => current.is_some(),
            Some(_) => true,
            None => named.machines.iter().filter(|machine| machine.reach() != Reach::Priced).any(due),
        };
        if !pending || earlier.is_stopped() {
            return Ok((report(progress, BTreeMap::new()), None));
        }
    }
    operator
        .claimed(run, Scope::everything(), format_args!("maintain {environment}"), async |claim| {
            let state = claim.state();
            if state.is_stopped() {
                return Ok((report(state.upkeep.as_deref(), BTreeMap::new()), None));
            }
            let mut progress = match (state.upkeep.as_deref(), window(named)) {
                (Some(held), open) if held.active.is_some() || open.is_some() => held.clone(),
                (_, Some(window)) => Progress { window, done: BTreeMap::new(), active: None },
                (latest, None) => return Ok((report(latest, BTreeMap::new()), None)),
            };
            let store = operator.store().await?;
            let campaign = Campaign { named, project: &operator.project, connections: operator.connections(named), claim, store, bound: run.parallel, follow };
            let mut deferred = BTreeMap::new();
            let result = run.bounded(async || campaign.hosts(&mut progress, &mut deferred).await).await;
            let receipt = match &result {
                Ok(()) => report(Some(&progress), deferred),
                Err(_) => report(claim.state().upkeep.as_deref(), deferred),
            };
            Ok((receipt, result.err()))
        })
        .await
}

fn window(named: &Environment) -> Option<Window> { named.maintenance.as_ref()?.window(Timestamp::now()).map(|(opens, closes)| Window { opens, closes }) }
