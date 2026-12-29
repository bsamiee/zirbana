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
use zirbana_machine::firewall;
use zirbana_machine::maintenance::{Attempt, Boot, Outstanding, Resolution, Update};
use zirbana_service_manager::{ActiveState, Control, FileKind, ProcessState, ServiceId, supervision};
use zirbana_ssh::Client;
use zirbana_state::{Scope, StateFailure};

use crate::host::paths::{EngineHome, RESOURCE_PREFIX};
use crate::host::{Host, Run};
use crate::ingress;
use crate::inventory::ssh;
use crate::machines::daemons::{manager, service_prefix};
use crate::machines::{connections::Connections, servers::unsupported};
use crate::operator::Operator;
use crate::ownership::{WorkloadLabel, ingress_project, labelled};
use crate::release::Running;
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::volumes::directories::Directory;
use crate::{DeploymentError, FailureClass};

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
    pub uncertain: Option<Outstanding>,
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

impl Window {
    fn due<'scope>(self, named: &'scope Environment, state: &'scope Snapshot) -> impl Iterator<Item = (&'scope Machine, Option<Timestamp>)> {
        let progress = state.upkeep.as_deref();
        let pending = progress.and_then(|held| held.active.as_ref()).map(|held| &held.machine);
        let candidates = named.machines.iter().filter(move |machine| machine.reach() != Reach::Priced && Some(&machine.id) != pending);
        candidates.filter_map(move |machine| {
            let name = machine.id.name();
            let previous = progress.and_then(|held| held.done.get(name)).filter(|done| state.hosts.get(name) == Some(&done.host));
            let last = previous.map(|done| done.outcome.completed);
            last.is_none_or(|time| time < self.opens).then_some((machine, last))
        })
    }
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
    pub(crate) fn forget(&mut self, name: &Name) {
        self.done.remove(name);
        drop(self.active.take_if(|held| held.machine.name() == name));
    }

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
    attempt: Attempt,
    initial_boot: Uuid,
    boot: Uuid,
    kernel: String,
    expected_kernel: Option<String>,
    workloads: BTreeSet<String>,
    daemons: Vec<ServiceId>,
    stage: Stage,
}

#[derive(Deserialize)]
struct Supervised {
    scope: supervision::Scope,
    on: Option<Id<{ Kind::Machine }>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Stage {
    Updating,
    Updated,
    Waiting(Work),
    Rebooting(Timestamp),
    Restoring,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Work {
    Updates,
    Reboot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Tick,
    Follow,
    Resolve(Uuid, Resolution),
}

struct Campaign<'run> {
    named: &'run Environment,
    project: &'run Project,
    connections: Connections<'run>,
    claim: &'run Claim,
    store: &'run ClaimStore,
    bound: NonZero<usize>,
    mode: Mode,
    uncertain: Option<Outstanding>,
}

impl Campaign<'_> {
    async fn save(&self, progress: &Progress) -> Result<(), DeploymentError> {
        self.claim
            .update(|state| {
                state.upkeep = Some(Box::new(progress.clone()));
                Ok(())
            })
            .await
    }

    async fn advance(&self, progress: &mut Progress, held: &mut HostUpdate, stage: Stage) -> Result<(), DeploymentError> {
        held.stage = stage;
        progress.active = Some(held.clone());
        self.save(progress).await
    }

    // --- [ADMISSION]

    async fn connect(&self, state: &Snapshot, target: &Machine, host: &str) -> Result<Client, DeploymentError> {
        let open = self.connections.client(target, state).await?;
        (self.connections.enrolled(target, state, &open).await? == host).ok_or_else(|| unsupported(target, "its SSH host identity changed during maintenance"))?;
        Ok(open)
    }

    async fn admit(&self, state: &Snapshot, target: &Machine, connection: &Client, host: &str, workloads: &BTreeSet<String>) -> Result<Vec<ServiceId>, DeploymentError> {
        let machine = zirbana_machine::Machine::from(connection.clone());
        let docker = Docker::connect(zirbana_docker::Host::from(connection))?;
        let name = self.named.id.name();
        let (peers, busy, containers, services) =
            tokio::join!(self.connections.peers(self.store), crate::workloads::running(self.store, name), docker.api().list_containers(None::<ListContainersOptions>), self.daemons(&machine));
        let peers = peers.map_err(|error| Report::new(error).to_string());
        self.connections.shared(state, peers.as_deref(), target, host, None).map_or(Ok(()), |reason| Err(unsupported(target, reason)))?;
        (!busy?.contains(target.id.name())).ok_or_else(|| unsupported(target, "it has a scheduled or requested workload running"))?;
        let frontend = ingress_project(self.project);
        let active = containers?
            .into_iter()
            .filter(|container| container.id.as_ref().is_none_or(|id| !workloads.contains(id)))
            .filter(|container| frontend.name == self.project.name || !frontend.owns(container.labels.as_ref()))
            .map(|container| format!("container {}", names(&container).next().or(container.id.as_deref()).unwrap_or("without an ID or name")));
        let (daemons, foreign) = services?;
        let deployed = self.deployed(state, target, &daemons).await?;
        let unrecorded = daemons.iter().filter(|id| !deployed.contains(*id)).map(|id| format!("service {id}"));
        let interrupted = foreign.into_iter().chain(unrecorded).chain(active).collect::<BTreeSet<_>>();
        interrupted.is_empty().ok_or_else(|| unsupported(target, format!("its maintenance also interrupts {}", interrupted.iter().format(", "))))?;
        Ok(daemons)
    }

    async fn daemons(&self, machine: &zirbana_machine::Machine) -> Result<(Vec<ServiceId>, Vec<String>), DeploymentError> {
        let home = machine.home().await?;
        let services = manager(machine.clone(), &home);
        let prefix = service_prefix(self.project);
        let controller = crate::controller::service_id(self.project);
        let scopes = supervision::Scope::ALL.into_iter().map(async |scope| {
            let cleanup = crate::machines::bootstrap::cleanup_name(EngineHome::new(scope, &home));
            let listed = services.statuses(scope, RESOURCE_PREFIX, BTreeSet::new(), None).await?;
            let listed = match (scope, listed) {
                (supervision::Scope::System, None) => return Err(DeploymentError::Reported("could not read the active system services".to_owned())),
                (_, listed) => listed.unwrap_or_default(),
            };
            let active = listed.into_iter().filter(|(_, status)| status.needs_stop()).filter_map(|(name, status)| {
                let id = ServiceId::new(name, scope);
                let owned = id == controller || id.name.strip_prefix(&prefix).is_some_and(|suffix| suffix.parse::<Name>().is_ok());
                let kind = services.loaded(&id, &status).filter(|_| !status.needs_reload && status.active == Some(ActiveState::Active));
                match (kind, status.process) {
                    (Some(FileKind::Timer), _) if id.name == cleanup => None,
                    (Some(FileKind::Service), ProcessState::Running { .. }) if owned && status.next.is_none() => Some(itertools::Either::Left(id)),
                    (Some(FileKind::Timer | FileKind::Service), process) if owned && !matches!(process, ProcessState::Running { .. }) => None,
                    _ => Some(itertools::Either::Right(format!("service {id}"))),
                }
            });
            Ok::<_, DeploymentError>(active.collect::<Vec<_>>())
        });
        Ok(join_all(scopes).await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().partition_map(core::convert::identity))
    }

    async fn deployed(&self, state: &Snapshot, target: &Machine, active: &[ServiceId]) -> Result<BTreeSet<ServiceId>, DeploymentError> {
        let prefix = service_prefix(self.project);
        let recorded = state.records.iter().filter_map(|(address, record)| {
            let (name, machine) = match address.segments() {
                [Segment::Daemon(name)] if !crate::workloads::recorded(state, address) => (name, None),
                [Segment::Machine(machine), Segment::Daemon(name)] if machine == target.id.name() => (name, Some(machine)),
                _ => return None,
            };
            let work = &record.standing.as_ref()?.work;
            let installed = serde_path_to_error::deserialize::<_, Supervised>(work).map(|unit| {
                let here = unit.on.as_ref().map(Id::name).or(machine) == Some(target.id.name());
                here.then(|| ServiceId::new(format!("{prefix}{name}"), unit.scope))
            });
            installed.transpose()
        });
        let mut deployed = recorded.collect::<Result<BTreeSet<_>, _>>()?;
        let controller = crate::controller::service_id(self.project);
        if active.contains(&controller) && crate::controller::enrolled(&self.store.environment(self.named.id.name()), target.id.name()).await? {
            deployed.insert(controller);
        }
        Ok(deployed)
    }

    // --- [MAINTENANCE]

    async fn hosts(&mut self, state: &Snapshot, opened: Option<Window>, progress: &mut Progress, deferred: &mut BTreeMap<Name, String>) -> Result<(), DeploymentError> {
        let resolving = matches!(self.mode, Mode::Resolve(..));
        let active = progress
            .active
            .as_ref()
            .map(|held| {
                let target = self.named.machines.iter().find(|machine| machine.id == held.machine && machine.reach() != Reach::Priced);
                let pending = target.and_then(|machine| recorded_host(state, machine).map(|host| (machine, host)));
                pending.filter(|(_, host)| *host == held.host).ok_or_else(|| DeploymentError::Unsupported {
                    target: held.machine.name().clone(),
                    reason: "the host of a pending maintenance operation no longer matches its recorded identity".to_owned(),
                })
            })
            .transpose()?;
        let previous = (progress.window, progress.done.len());
        progress.window = opened.unwrap_or(progress.window);
        progress.done.retain(|name, done| state.hosts.get(name) == Some(&done.host));
        if !resolving && previous != (progress.window, progress.done.len()) {
            self.save(progress).await?;
        }
        let scheduled = opened
            .filter(|_| !resolving)
            .into_iter()
            .flat_map(|window| window.due(self.named, state))
            .filter_map(|(machine, last)| {
                let name = machine.id.name();
                match recorded_host(state, machine) {
                    Some(host) => Some(((last, name), (machine, host))),
                    None => {
                        deferred.insert(name.clone(), "maintenance needs a recorded host with its current connection and capacity".to_owned());
                        None
                    }
                }
            })
            .sorted_by_key(|&(order, _)| order)
            .map(|(_, task)| task);
        let mut failures = Vec::new();
        for (target, host) in active.into_iter().chain(scheduled) {
            if progress.active.is_none() && opened != window(self.named) {
                break;
            }
            let name = target.id.name();
            match self.maintain(state, target, host, progress).await {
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

    async fn maintain(&mut self, state: &Snapshot, target: &Machine, host: &str, progress: &mut Progress) -> Result<Option<Completed>, DeploymentError> {
        let (mut connection, mut held) = match &progress.active {
            Some(active) => (None, active.clone()),
            None => {
                let open = self.connect(state, target, host).await?;
                let system = zirbana_machine::Machine::from(open.clone()).maintenance_system().await?;
                let update = HostUpdate {
                    machine: target.id.clone(),
                    host: host.to_owned(),
                    attempt: Attempt { host: system.boot.host, id: Uuid::new_v4() },
                    initial_boot: system.boot.id,
                    boot: system.boot.id,
                    kernel: system.kernel_packages,
                    expected_kernel: None,
                    workloads: BTreeSet::new(),
                    daemons: Vec::new(),
                    stage: Stage::Updating,
                };
                (Some(open), update)
            }
        };
        let within = crate::changes::operation_timeout(&(&target.id).into());
        let mut began = Instant::now();
        loop {
            let received = async {
                let open = match connection.take().filter(|open| !open.is_closed()) {
                    Some(open) => open,
                    None => self.connect(state, target, host).await?,
                };
                let machine = zirbana_machine::Machine::from(open.clone());
                let boot = machine.boot().await?;
                Ok::<_, DeploymentError>((open, machine, boot))
            };
            let (open, machine, boot) = match received.await {
                Ok(found) => found,
                Err(error) if matches!(held.stage, Stage::Rebooting(..) | Stage::Restoring) && matches!(error.class(), FailureClass::Retry | FailureClass::Unavailable) && began.elapsed() < within => {
                    tracing::debug!(%error, machine = %target.id, "waiting for its connection after upkeep");
                    if self.mode == Mode::Tick {
                        return Ok(None);
                    }
                    sleep(Duration::from_secs(5)).await;
                    continue;
                }
                Err(error) => return Err(error),
            };
            (boot.host == held.attempt.host).ok_or_else(|| unsupported(target, "its machine ID changed during maintenance"))?;
            let same_boot = boot.id == held.boot;
            connection = Some(open.clone());
            let waiting = matches!(held.stage, Stage::Waiting(_));
            let settled = waiting && same_boot;
            let work = match held.stage {
                Stage::Updating | Stage::Waiting(Work::Updates) => {
                    let status = match &progress.active {
                        Some(pending) => self.updates(target, &machine, pending.attempt).await?,
                        None => Update::Absent,
                    };
                    let failure = match status {
                        Update::Running => {
                            if waiting {
                                self.advance(progress, &mut held, Stage::Updating).await?;
                            }
                            if self.mode == Mode::Tick || began.elapsed() >= within {
                                return Ok(None);
                            }
                            sleep(Duration::from_secs(5)).await;
                            continue;
                        }
                        Update::Finished => {
                            self.advance(progress, &mut held, Stage::Updated).await?;
                            continue;
                        }
                        Update::Failed(reason) => {
                            let unit = held.attempt.unit();
                            Some(unsupported(target, format!("its update unit `{unit}` ended with {reason}. Its output is in journalctl -u {unit}")))
                        }
                        Update::Uncertain(outstanding) => {
                            let failure = unsupported(target, self.uncertain.insert(outstanding).to_string());
                            if settled {
                                return Err(failure);
                            }
                            Some(failure)
                        }
                        Update::Interrupted | Update::Absent if settled && window(self.named).is_none() => return Ok(None),
                        Update::Interrupted => {
                            self.claim.require_current().await?;
                            machine.reset_updates(held.attempt).await?;
                            None
                        }
                        Update::Absent => None,
                    };
                    if let Some(failure) = failure {
                        let recover = async {
                            self.claim.require_current().await?;
                            let reset = machine.reset_updates(held.attempt).await.map_err(DeploymentError::from);
                            let restored = self.settle(state, target, &open, Some(&held), within).await.map(drop);
                            DeploymentError::cleaned(restored, reset)?;
                            self.advance(progress, &mut held, Stage::Waiting(Work::Updates)).await
                        };
                        return DeploymentError::cleaned(Err(failure), recover.await);
                    }
                    Work::Updates
                }
                Stage::Updated => {
                    self.claim.require_current().await?;
                    machine.end_updates(held.attempt).await?;
                    began = Instant::now();
                    let system = machine.maintenance_system().await?;
                    held.expected_kernel = system.default_kernel;
                    let changed = system.boot.id == held.boot && system.kernel_packages != held.kernel;
                    if !system.reboot_required && !changed {
                        self.advance(progress, &mut held, Stage::Restoring).await?;
                        continue;
                    }
                    held.boot = system.boot.id;
                    Work::Reboot
                }
                Stage::Waiting(Work::Reboot) | Stage::Rebooting(_) if !same_boot => {
                    self.advance(progress, &mut held, Stage::Restoring).await?;
                    continue;
                }
                Stage::Waiting(Work::Reboot) if window(self.named).is_none() => return Ok(None),
                Stage::Waiting(Work::Reboot) => Work::Reboot,
                Stage::Rebooting(requested) if began.elapsed() >= within => return Err(unsupported(target, format!("the reboot requested at {requested} has not finished"))),
                Stage::Rebooting(requested) if Timestamp::now().duration_since(requested) >= jiff::SignedDuration::from_mins(1) => Work::Reboot,
                Stage::Rebooting(..) if self.mode == Mode::Tick => return Ok(None),
                Stage::Rebooting(..) => {
                    sleep(Duration::from_secs(5)).await;
                    continue;
                }
                Stage::Restoring => {
                    self.settle(state, target, &open, Some(&held), within).await?;
                    let rebooted = boot.id != held.initial_boot;
                    if rebooted && let Some(expected) = &held.expected_kernel {
                        let current = machine.maintenance_system().await?.kernel;
                        (current == *expected).ok_or_else(|| unsupported(target, format!("it booted kernel {current} where its boot configuration selected {expected}")))?;
                    }
                    let outcome = Maintained { machine: held.machine, rebooted, completed: Timestamp::now() };
                    return Ok(Some(Completed { host: held.host, outcome }));
                }
            };
            let workloads = self.settle(state, target, &open, (!settled).then_some(&held), within).await?;
            let admission = OptionFuture::from(window(self.named).map(|_| self.admit(state, target, &open, host, &workloads))).await.transpose();
            let Ok(Some(daemons)) = admission else {
                if progress.active.is_some() && !settled {
                    self.advance(progress, &mut held, Stage::Waiting(work)).await?;
                }
                return admission.map(|_| None);
            };
            held.workloads = workloads;
            held.daemons = daemons;
            let dispatch = match work {
                Work::Updates if !same_boot => {
                    let system = machine.maintenance_system().await?;
                    held.boot = system.boot.id;
                    held.kernel = system.kernel_packages;
                    Stage::Updating
                }
                Work::Updates => Stage::Updating,
                Work::Reboot => Stage::Rebooting(Timestamp::now()),
            };
            self.advance(progress, &mut held, dispatch).await?;
            self.claim.require_current().await?;
            if window(self.named).is_none() {
                self.advance(progress, &mut held, Stage::Waiting(work)).await?;
                return Ok(None);
            }
            match work {
                Work::Updates => {
                    machine.start_updates(held.attempt).await?;
                    tracing::info!(machine = %target.id, "started security and Docker updates");
                }
                Work::Reboot => {
                    machine.reboot(Boot { host: held.attempt.host, id: held.boot }).await?;
                    tracing::info!(machine = %target.id, "reboot requested");
                    connection = None;
                }
            }
            if self.mode == Mode::Tick {
                return Ok(None);
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    async fn updates(&mut self, target: &Machine, machine: &zirbana_machine::Machine, attempt: Attempt) -> Result<Update, DeploymentError> {
        let status = machine.update_progress(attempt).await?;
        let Mode::Resolve(invocation, decision) = self.mode else { return Ok(status) };
        let Update::Uncertain(outstanding) = status else { return Err(unsupported(target, format!("no package command awaits a decision for {invocation}"))) };
        (outstanding.invocation == invocation && outstanding.attempt == attempt).ok_or_else(|| {
            self.uncertain = Some(outstanding);
            unsupported(target, format!("the command awaiting a decision is {} instead of {invocation}", outstanding.invocation))
        })?;
        self.claim.require_current().await?;
        machine.resolve_update(&outstanding, decision).await.map_err(|error| {
            DeploymentError::from(error).during(format!("resolve package command {invocation}. Run maintain {} without a decision to read the current outcome", self.named.id.name()))
        })?;
        self.mode = Mode::Follow;
        Ok(machine.update_progress(attempt).await?)
    }

    // --- [RESTORATION]

    async fn settle(&self, state: &Snapshot, target: &Machine, connection: &Client, resume: Option<&HostUpdate>, within: Duration) -> Result<BTreeSet<String>, DeploymentError> {
        let docker = self.claim.fenced(Docker::connect(zirbana_docker::Host::from(connection))?);
        let ready = async {
            loop {
                match docker.daemon().await {
                    Ok(_) => break,
                    Err(_) => sleep(Duration::from_secs(2)).await,
                }
            }
            let machine = zirbana_machine::Machine::from(connection.clone());
            let mounts = state.volumes.0.iter().filter(|(point, _)| point.replica.machine.as_ref() == Some(target.id.name()));
            for (point, retained) in mounts {
                drop(Directory::on_host(state, self.project, &docker, &point.replica.owner, retained).await?);
            }
            let workloads = self.workloads(&docker, state, target, resume.map(|held| &held.workloads)).await?;
            let services = resume.filter(|held| !held.daemons.is_empty()).map(|held| self.restore_daemons(state, target, &machine, &held.daemons));
            OptionFuture::from(services).await.transpose()?;
            self.routes(state, target, &docker, within).await?;
            let address = crate::changes::machine_address(target.id.name(), Some(Segment::Runtime));
            let managed = state.declared.iter().flat_map(|named| &named.machines).any(|host| host.id == target.id && host.upkeep.firewall);
            let upkeep = state.record(&address).and_then(|record| record.standing.as_ref()?.work.get("upkeep"));
            let recorded = upkeep.map(serde_path_to_error::deserialize::<_, configuration::Recorded>).transpose()?;
            recorded.is_none_or(|policy| policy.firewall == managed).ok_or_else(|| unsupported(target, "its host firewall change has not finished deploying"))?;
            let applied = match state.output::<BTreeSet<firewall::Firewall>>(&address, configuration::FIREWALL)? {
                Some(policies) if policies.len() == usize::from(managed) => policies,
                None if !managed => return Ok(workloads),
                _ => return Err(unsupported(target, "its firewall has no settled policy for the applied configuration")),
            };
            let policy = firewall::observe(&machine, crate::ownership::owner(self.project)).await?;
            let active = !managed || policy.boot_unit? && policy.persistent_rules && policy.live?.is_some_and(|rules| rules.matches == Some(true));
            (policy.policy == applied && active).ok_or_else(|| unsupported(target, "its installed firewall rules, boot service or active rules differ from the applied policy"))?;
            Ok(workloads)
        };
        tokio::time::timeout(within, ready).await.map_err(|_| unsupported(target, "Docker and its workloads did not return after maintenance"))?
    }

    async fn restore_daemons(&self, state: &Snapshot, target: &Machine, machine: &zirbana_machine::Machine, active: &[ServiceId]) -> Result<(), DeploymentError> {
        let deployed = self.deployed(state, target, active).await?;
        let services = manager(machine.clone(), &machine.home().await?);
        let daemons = stream::iter(active.iter().filter(|id| deployed.contains(*id))).map(async |id| {
            let observed = async || {
                services
                    .status(id.scope, &id.name)
                    .await?
                    .filter(|status| status.next.is_none() && !status.needs_reload && services.loaded(id, status) == Some(FileKind::Service))
                    .ok_or_else(|| unsupported(target, format!("recorded service {id} is not loaded from its installed file")))
            };
            let status = match observed().await? {
                status if status.active == Some(ActiveState::Active) => status,
                _ => {
                    services.control_with(id, Control::Start, async || self.claim.require_current().await.map_err(DeploymentError::from)).await?;
                    observed().await?
                }
            };
            matches!((status.active, status.process), (Some(ActiveState::Active), ProcessState::Running { .. })).ok_or_else(|| unsupported(target, format!("recorded service {id} did not resume")))
        });
        daemons.buffer_unordered(self.bound.get()).try_collect().await
    }

    async fn routes(&self, state: &Snapshot, target: &Machine, docker: &Docker, within: Duration) -> Result<(), DeploymentError> {
        let applied = state.declared.as_deref().ok_or_else(|| unsupported(target, "its applied environment is missing"))?;
        let affected = applied
            .machines
            .iter()
            .filter(|&host| {
                let via = |connected: &&Machine| applied.machines.iter().find(|jump| connected.connection.jump.as_ref() == Some(&jump.id));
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
            let proxy = match gateway {
                local if local.id == target.id => docker.clone(),
                gateway => {
                    let host = recorded_host(state, gateway).ok_or_else(|| unsupported(gateway, "its route gateway no longer matches its applied connection or capacity"))?;
                    let connection = self.connect(state, gateway, host).await?;
                    self.claim.fenced(Docker::connect(zirbana_docker::Host::from(&connection))?)
                }
            };
            ingress::recover_host_routes(&proxy, self.project, gateway, state, within).await.map_err(|error| error.at(Segment::Machine(gateway.id.name().clone())))
        });
        DeploymentError::all(recovering.buffer_unordered(self.bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }

    async fn workloads(&self, docker: &Docker, state: &Snapshot, target: &Machine, resume: Option<&BTreeSet<String>>) -> Result<BTreeSet<String>, DeploymentError> {
        let resumes = |id: &str| resume.is_some_and(|ids| ids.contains(id));
        let containers = docker.project_containers(self.project).await?;
        let current = ssh::current(self.project, &containers).filter_map(|(name, held)| Some((held.id.as_deref()?, name))).collect::<BTreeMap<_, _>>();
        let releases = state.apps().filter_map(|(_, record)| record.standing.as_ref()).filter_map(|request| Running::read(request).transpose()).collect::<Result<Vec<_>, _>>()?;
        let routes = ingress::recorded_publications(state)?;
        let installed = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_)] | [Segment::Instance(_), Segment::Runtime]));
        let installed = installed
            .filter_map(|(_, record)| record.outputs()?.values.get(crate::state::CONTAINERS)?.get(target.id.name().as_ref())?.as_object())
            .flat_map(serde_json::Map::values)
            .filter_map(serde_json::Value::as_str);
        let ingress = routes.iter().any(|(_, held)| held.gateway == target.id && !held.is_empty());
        let proxy = OptionFuture::from(ingress.then_some(async { ingress::retained_proxy(docker, self.project).await?.ok_or_else(|| unsupported(target, "the recorded ingress proxy is absent")) }))
            .await
            .transpose()?;
        let proxy_id = proxy.as_ref().map(|(proxy, _)| proxy.host.container.as_str());
        let tunnels = state.standing().filter(|address| ingress && address.kind() == Kind::Tunnel).filter_map(|address| state.held(address).transpose());
        let expected = tunnels.map(|held| held.map(|tunnel| ingress::edge::connector_name(self.project, &tunnel.identity.id))).collect::<Result<BTreeSet<_>, _>>()?;
        let connectors = containers.iter().filter_map(|held| {
            let id = held.id.as_deref()?;
            let name = labelled(held.labels.as_ref(), WorkloadLabel::Ingress)?;
            let active = matches!(held.state, Some(ContainerSummaryStateEnum::RUNNING)) || resumes(id);
            (active && expected.contains(name) && current.get(id)?.as_ref() == name).then_some(id)
        });
        let apps = releases.iter().flat_map(|release| release.on(target.id.name()));
        let served = routes.iter().filter_map(|(_, route)| route.backends.get(target.id.name())).flatten().map(String::as_str);
        let selected = installed.chain(apps).chain(served).chain(connectors).filter(|&id| Some(id) != proxy_id).collect::<BTreeSet<_>>();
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
            let name = current.get(id).ok_or_else(changed)?;
            let held = docker.container(id).await?.filter(|held| self.project.owns(labels(held)) && name_of(held) == Some(name.as_ref())).ok_or_else(changed)?;
            let stopped = matches!(held.state.as_ref().and_then(|process| process.status.as_ref()), Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::EXITED));
            if stopped && !is_running(&held) && resumes(id) {
                docker.launch(id).await?;
            }
            docker.wait_ready_as_recorded(self.project, &held).await?;
            Ok::<_, DeploymentError>(id.to_owned())
        });
        let mut active = restoring.buffer_unordered(self.bound.get()).try_collect::<BTreeSet<_>>().await?;
        if let Some((proxy, stopped)) = proxy {
            let id = proxy.host.container;
            if stopped {
                resumes(&id).ok_or_else(|| unsupported(target, "the current ingress proxy was already stopped before maintenance"))?;
                docker.launch(&id).await?;
            }
            active.insert(id);
        }
        Ok(active)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn recorded_host<'state>(state: &'state Snapshot, machine: &Machine) -> Option<&'state str> {
    let prior = state.declared.as_ref()?.machines.iter().find(|old| old.id == machine.id)?;
    let current = prior.capacity == machine.capacity && prior.connection == machine.connection && prior.origin == machine.origin;
    state.hosts.get(machine.id.name()).filter(|_| current).map(String::as_str)
}

pub(crate) fn unavailable(state: &Snapshot) -> Option<&Name> {
    let active = state.upkeep.as_ref()?.active.as_ref()?;
    (!matches!(active.stage, Stage::Waiting(_)) && state.hosts.get(active.machine.name()) == Some(&active.host)).then(|| active.machine.name())
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let (_, failure) = maintain(run, document, environment, host, Mode::Tick).await?;
    failure.map_or(Ok(()), Err)
}

pub(crate) async fn maintain(run: &Run, document: &Document, environment: &Name, host: &Host, mode: Mode) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
    let named = document.environment(environment).ok_or_else(|| DeploymentError::Unplanned { name: environment.clone() })?;
    let report = |state: &Snapshot, deferred, uncertain| {
        let progress = state.upkeep.as_deref();
        let open = window(named);
        let window = open.or_else(|| progress.map(|progress| progress.window));
        let hosts = progress.into_iter().flat_map(|progress| progress.done.values()).filter(|held| state.hosts.get(held.outcome.machine.name()) == Some(&held.host));
        MaintenanceReport {
            environment: environment.clone(),
            window,
            open: open.is_some(),
            hosts: hosts.filter(|held| window.is_some_and(|window| held.outcome.completed >= window.opens)).map(|held| held.outcome.clone()).collect(),
            pending: progress.and_then(|progress| progress.active.as_ref().map(|held| held.machine.clone())),
            uncertain,
            deferred,
        }
    };
    let operator = Operator::connecting(run, document, Some(named), host);
    let current = window(named);
    if mode == Mode::Tick || mode == Mode::Follow && current.is_none() {
        let earlier = operator.state().await?;
        let progress = earlier.upkeep.as_deref();
        let pending = match progress.and_then(|log| log.active.as_ref()) {
            Some(HostUpdate { stage: Stage::Waiting(Work::Updates), .. }) if mode == Mode::Tick => current.is_some(),
            Some(_) => true,
            None => current.is_some_and(|window| window.due(named, &earlier).any(|(machine, _)| earlier.hosts.contains_key(machine.id.name()))),
        };
        if !pending || earlier.is_stopped() {
            return Ok((report(&earlier, BTreeMap::new(), None), None));
        }
    }
    operator
        .claimed(run, Scope::everything(), format_args!("maintain {environment}"), async |claim| {
            let state = claim.state();
            let stopped = state.is_stopped();
            let earlier = state.upkeep.as_deref();
            let pending = earlier.and_then(|progress| progress.active.as_ref()).map(|held| held.stage);
            if let Mode::Resolve(invocation, _) = mode
                && (stopped || !matches!(pending, Some(Stage::Updating | Stage::Waiting(Work::Updates))))
            {
                return Err(DeploymentError::Unsupported { target: environment.clone(), reason: format!("no package command awaits a decision for {invocation}") });
            }
            let opened = window(named);
            let mut progress = match (earlier, opened) {
                (Some(held), _) if !stopped && (pending.is_some() || opened.is_some()) => held.clone(),
                (None, Some(window)) if !stopped => Progress { window, done: BTreeMap::new(), active: None },
                _ => return Ok((report(&state, BTreeMap::new(), None), None)),
            };
            let store = operator.store().await?;
            let mut campaign = Campaign { named, project: &operator.project, connections: operator.connections(named), claim, store, bound: run.parallel, mode, uncertain: None };
            let mut deferred = BTreeMap::new();
            let result = run.bounded(async || campaign.hosts(&state, opened, &mut progress, &mut deferred).await).await;
            Ok((report(&claim.state(), deferred, campaign.uncertain), result.err()))
        })
        .await
}

fn window(named: &Environment) -> Option<Window> { named.maintenance.as_ref()?.window(Timestamp::now()).map(|(opens, closes)| Window { opens, closes }) }
