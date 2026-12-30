use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::Docker;
use zirbana_docker::containers::names;
use zirbana_machine::docker::{DISTRIBUTED, PACKAGES};
use zirbana_maintenance::{Answer, Boot, Maintenance, Stop, Updates};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_provisioning::record::{Record, Waiting};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{ActiveState, Control, ProcessState, ServiceId, ServiceStatus};

use super::{Lifecycle, RECHECK, awaiting, is_disturbing, limit, open, operation, proceed};
use crate::DeploymentError;
use crate::application::workloads;
use crate::changes::machine_address;
use crate::definition::target;
use crate::errors::unsupported_by;
use crate::host::ownership::ingress_project;
use crate::host::paths::RESOURCE_PREFIX;
use crate::host::{Host, Run};
use crate::machines::aliases::Aliases;
use crate::machines::bootstrap::is_cleanup;
use crate::machines::daemons::{manager, service_prefix};
use crate::operator::Operator;
use crate::state::availability::{Availability, HostUpdate, UpdateOutcome};
use crate::state::work::lifecycle::{ChangeStage, MachineAddition, MachineChange, Return};
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_mins(1);

const PROGRESS: Duration = Duration::from_secs(1);

const UPDATE: Duration = Duration::from_hours(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaintenanceReport {
    pub environment: Name,
    pub window: Option<Window>,
    pub hosts: BTreeMap<Id<{ Kind::Machine }>, HostUpdate>,
    pub pending: Option<Id<{ Kind::Machine }>>,
    pub deferred: BTreeMap<Id<{ Kind::Machine }>, String>,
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
    pub(super) fn current(environment: &Environment) -> Option<Self> {
        let (opens, closes) = environment.maintenance.as_ref()?.window(Timestamp::now())?;
        Some(Self { opens, closes })
    }
}

// --- [SCHEDULE]

#[derive(Default)]
struct Schedule<'run> {
    due: Vec<&'run Machine>,
    deferred: BTreeMap<Id<{ Kind::Machine }>, String>,
}

impl<'run> Schedule<'run> {
    fn new(environment: &'run Environment, state: &Snapshot, window: Window, is_requested: bool) -> Self {
        let last = |machine: &Machine| state.condition(machine.id.name())?.updated.as_ref().filter(|update| state.hosts.get(&machine.id) == Some(&update.host_key));
        let is_due = |machine: &&Machine| {
            let is_repeated = |update: &HostUpdate| match update.outcome {
                _ if update.at < window.opens => true,
                UpdateOutcome::Stopped { .. } => is_requested,
                UpdateOutcome::Deferred { .. } => is_requested || Timestamp::now() > update.at + RECHECK,
                UpdateOutcome::Completed | UpdateOutcome::Restarted | UpdateOutcome::RestartDue => false,
            };
            !is_builder(state, machine) && last(machine).is_none_or(is_repeated)
        };
        let due = environment.hosts().filter(is_due).sorted_by_key(|machine| (last(machine).map(|update| update.at), &machine.id));
        let (due, deferred) = due.partition_map(|machine| match (state.availability(machine), last(machine).map(|update| &update.outcome)) {
            _ if !is_recorded(state, machine) => Either::Right((machine.id.clone(), "maintenance needs a recorded host with its current connection and capacity".to_owned())),
            (Availability::Active, Some(UpdateOutcome::Stopped { reason, repeats: false })) if !is_requested => Either::Right((machine.id.clone(), reason.clone())),
            (Availability::Active, _) => Either::Left(machine),
            (availability, _) => Either::Right((machine.id.clone(), format!("it is {availability}"))),
        });
        Self { due, deferred }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STAGES]

impl Lifecycle<'_> {
    pub(super) async fn prepare(&self) -> Result<ChangeStage, DeploymentError> {
        let updates = Updates { packages: PACKAGES.into_iter().chain(DISTRIBUTED).map(str::to_owned).collect(), services: ["containerd", "docker"].map(str::to_owned).into() };
        let host = self.host(&self.claim.state()).await?;
        let (boot, services) = (Boot::observe(&host).await?, manager(host.clone(), &host.home().await?));
        let prefix = service_prefix(&self.operator.project);
        let running = async |scope| {
            let listed = services.statuses(scope, &prefix, None).await?.unwrap_or_default();
            Ok::<_, DeploymentError>(listed.into_iter().filter(|(_, status)| is_running(status)).map(move |(name, _)| ServiceId { name, scope }))
        };
        let running = running(Scope::System).await?.chain(running(Scope::User).await?).collect();
        Ok(ChangeStage::Updating { maintenance: Box::new(Maintenance::new(boot, updates, UPDATE).with_kernel_retry(self.is_requested)), running })
    }

    pub(super) async fn resume(&self, running: &BTreeSet<ServiceId>) -> Result<BTreeSet<Address>, DeploymentError> {
        if running.is_empty() {
            return Ok(BTreeSet::new());
        }
        let host = self.host(&self.claim.state()).await?;
        let (services, prefix) = (manager(host.clone(), &host.home().await?), service_prefix(&self.operator.project));
        let resuming = stream::iter(running).map(async |id: &ServiceId| {
            let stopped = services.status(id).await?.filter(|status| status.active.is_some() && !is_running(status));
            let resumed = OptionFuture::from(stopped.map(|_| services.control_with(id, Control::Start, async || Ok::<_, DeploymentError>(self.claim.admit().await?)))).await;
            let is_down = match resumed {
                None => false,
                Some(started) => started.is_err() || !services.status(id).await?.is_some_and(|status| is_running(&status)),
            };
            let daemon = id.name.strip_prefix(&prefix).and_then(|name| Id::<{ Kind::Daemon }>::parse_name(name).ok());
            Ok::<_, DeploymentError>(daemon.filter(|_| is_down).map(|daemon| Address::from(&daemon)))
        });
        Ok(resuming.buffer_unordered(self.run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().flatten().collect())
    }

    pub(super) async fn update(&self, maintenance: Maintenance, running: BTreeSet<ServiceId>) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        let state = self.claim.state();
        let stage = |maintenance| ChangeStage::Updating { maintenance: Box::new(maintenance), running: running.clone() };
        let refusal = match (maintenance.since(), maintenance.silent_since()) {
            (None, None) if Window::current(self.environment).is_none() => Some("its window closed before the updates began".to_owned()),
            (None, None) => admit(self.operator, self.environment, &state, self.machine).await.err().map(|refusal| Report::new(refusal).to_string()),
            (Some(_), _) | (_, Some(_)) => None,
        };
        match (refusal, maintenance.work()) {
            (Some(reason), zirbana_maintenance::Work::Updates) => return self.conclude(UpdateOutcome::Deferred { reason }, running).await,
            (Some(_), zirbana_maintenance::Work::Restart) => return self.conclude(UpdateOutcome::RestartDue, running).await,
            (None, zirbana_maintenance::Work::Updates | zirbana_maintenance::Work::Restart) => (),
        }
        let looking = async { Ok::<_, DeploymentError>(maintenance.perform(&self.host(&state).await?).await?) };
        let answer = match timeout(LOOK, looking).await {
            Err(_) => Answer::Unreachable,
            Ok(Err(error)) if error.class().is_transient() => Answer::Unreachable,
            Ok(answer) => answer?,
        };
        let now = Timestamp::now();
        let is_absent = |since: &Timestamp| Duration::try_from(now.duration_since(*since)).is_ok_and(|silence| silence > limit(self.machine));
        match maintenance.next(answer, now) {
            zirbana_maintenance::Next::Wait(next) if let Some(since) = next.silent_since().filter(is_absent) => {
                let reason = format!("it has not answered since {since}. If it is lost, state so with `zirbana machine fence {} {}`", self.environment.id.name(), self.machine.id);
                Ok(awaiting(stage(next), reason))
            }
            zirbana_maintenance::Next::Wait(next) => Ok(Next::Wait { stage: stage(next), until: Until::After(PROGRESS), reason: "its updates run or it restarts".to_owned() }),
            zirbana_maintenance::Next::Restart { maintenance, .. } => Ok(Next::Stage(stage(maintenance))),
            zirbana_maintenance::Next::Stopped(stop) => {
                let repeats = stop != Stop::Replaced;
                self.conclude(UpdateOutcome::Stopped { reason: stop.to_string(), repeats }, running).await
            }
            zirbana_maintenance::Next::Complete { restarted } => self.conclude(if restarted { UpdateOutcome::Restarted } else { UpdateOutcome::Completed }, running).await,
        }
    }

    async fn conclude(&self, outcome: UpdateOutcome, running: BTreeSet<ServiceId>) -> Result<Next<ChangeStage, Outputs<Infrastructure>>, DeploymentError> {
        record(self.claim, self.machine, outcome).await?;
        Ok(Next::Stage(ChangeStage::Returning(Return { since: Timestamp::now(), running })))
    }

    pub(super) async fn host(&self, state: &Snapshot) -> Result<zirbana_machine::Machine, DeploymentError> {
        let connections = self.operator.connections(self.environment);
        let client = connections.client(self.machine, state).await?;
        let host_key = connections.enrolled(self.machine, state, &client).await?;
        (state.hosts.get(&self.machine.id) == Some(&host_key)).ok_or_else(|| unsupported_by(self.name(), "its SSH host identity changed during maintenance"))?;
        Ok(client.into())
    }
}

// --- [ADMISSION]

pub(super) async fn next<'run>(run: &Run, operator: &Operator<'_>, environment: &'run Environment, state: &Snapshot, window: Window) -> Result<Option<&'run Machine>, DeploymentError> {
    let admitted = stream::iter(Schedule::new(environment, state, window, false).due).map(Ok).try_filter_map(async |machine| match admit(operator, environment, state, machine).await {
        Ok(()) => Ok::<_, DeploymentError>(Some(machine)),
        Err(refusal) => {
            let outcome = UpdateOutcome::Deferred { reason: Report::new(refusal).to_string() };
            operator.claimed(run, zirbana_state::Scope::write([operation(machine)]), format_args!("defer {}", machine.id), async |claim| record(claim, machine, outcome).await).await?;
            Ok(None)
        }
    });
    pin!(admitted).try_next().await
}

async fn admit(operator: &Operator<'_>, environment: &Environment, state: &Snapshot, machine: &Machine) -> Result<(), DeploymentError> {
    let name = machine.id.name();
    let reasons =
        timeout(LOOK, Box::pin(interruptions(operator, environment, state, machine))).await.map_err(|_| unsupported_by(name, format!("it did not say within {LOOK:?} what runs there")))??;
    reasons.is_empty().ok_or_else(|| unsupported_by(name, reasons.iter().format(", ").to_string()))
}

async fn interruptions(operator: &Operator<'_>, environment: &Environment, state: &Snapshot, machine: &Machine) -> Result<BTreeSet<String>, DeploymentError> {
    let (connections, frontend) = (operator.connections(environment), ingress_project(&operator.project));
    let client = connections.client(machine, state).await?;
    let runtime = state.work(&machine_address(machine.id.name(), Some(Segment::Runtime)));
    let docker = runtime.map(|_| operator.engine(&client)).transpose()?;
    let host = zirbana_machine::Machine::from(client);
    let services = manager(host.clone(), &host.home().await?);
    let active = async |scope| Ok::<_, DeploymentError>(services.statuses(scope, RESOURCE_PREFIX, None).await?.unwrap_or_default());
    let (aliases, occupied, running, system, user) = tokio::join!(
        Aliases::read(&connections, state),
        workloads::running(operator.store().await?, environment.id.name()),
        OptionFuture::from(docker.as_ref().map(Docker::running_containers)),
        active(Scope::System),
        active(Scope::User)
    );
    let shared = aliases.map_err(|error| error.during("read the servers of other environments"))?.sharing(machine.id.name(), None);
    let occupied = occupied?.contains(&machine.id).then(|| "a scheduled or requested workload is running there".to_owned());
    let containers = running.transpose()?.into_iter().flatten().filter(|container| ![&operator.project, &frontend].into_iter().any(|project| project.owns(container.labels.as_ref())));
    let containers = containers.map(|container| format!("it also interrupts container {}", names(&container).next().or(container.id.as_deref()).unwrap_or("without an ID or name")));
    let prefix = service_prefix(&operator.project);
    let units = system?.into_iter().chain(user?).filter(|(unit, status)| status.needs_stop() && !unit.starts_with(&prefix) && !is_cleanup(unit));
    let units = units.map(|(unit, _)| format!("it also interrupts service {unit}"));
    Ok(shared.into_iter().chain(occupied).chain(containers).chain(units).collect())
}

// --- [COMMAND]

pub(crate) async fn maintain(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
    let state = operator.state().await?;
    let window = Window::current(named).filter(|_| !state.is_stopped());
    let Schedule { due, deferred } = window.map_or_default(|window| Schedule::new(named, &state, window, true));
    let updating = named.machines.iter().filter(|machine| matches!(open(&state, machine), Some(Work::MachineChange(MachineChange::Update))));
    let updating = updating.chain(due).collect::<Vec<_>>();
    let is_open = async |machine: &Machine| {
        let state = operator.state().await?;
        let is_alone = !named.machines.iter().filter(|other| other.id != machine.id).any(|other| open(&state, other).is_some_and(is_disturbing));
        Ok::<_, DeploymentError>(is_alone && (open(&state, machine).is_some() || Window::current(named).is_some()))
    };
    let updated = stream::iter(updating.iter().copied()).map(Ok).try_take_while(|&machine| is_open(machine)).and_then(async |machine| {
        let updated = async {
            let state = operator.state().await?;
            if open(&state, machine).is_none() {
                admit(&operator, named, &state, machine).await?;
            }
            proceed(run, &operator, machine, Some(MachineChange::Update.into()), None).await?;
            match operator.state().await?.condition(machine.id.name()).and_then(|condition| condition.updated.as_ref()).map(|update| &update.outcome) {
                Some(UpdateOutcome::Stopped { reason, .. } | UpdateOutcome::Deferred { reason }) => Err(unsupported_by(machine.id.name(), reason.clone())),
                Some(UpdateOutcome::Completed | UpdateOutcome::Restarted | UpdateOutcome::RestartDue) | None => Ok(()),
            }
        };
        Ok((machine.id.clone(), updated.await.err()))
    });
    let updated = updated.try_collect::<BTreeMap<_, _>>().await?;
    let untouched = updating.iter().filter(|machine| !updated.contains_key(&machine.id));
    let untouched = untouched.map(|machine| (machine.id.clone(), "its window closed first, or another machine is updated, replaced or lost".to_owned())).collect::<BTreeMap<_, _>>();
    let failures = updated.into_iter().filter_map(|(machine, failure)| Some((machine, failure?))).collect::<BTreeMap<_, _>>();
    let reasons = failures.iter().map(|(machine, failure)| (machine.clone(), Report::new(failure).to_string()));
    let deferred = deferred.into_iter().chain(untouched).chain(reasons).collect();
    let state = operator.state().await?;
    let is_left = |machine: &Id<{ Kind::Machine }>| {
        let change = state.record(&Address::from(machine).operation()).and_then(Record::open);
        change.and_then(|change| change.waiting.as_ref()).is_some_and(Waiting::requires_action)
    };
    let failures = failures.into_iter().map(|(machine, failure)| {
        let failure = if failure.is_awaited() && is_left(&machine) { DeploymentError::Unresolved("the update of this machine") } else { failure };
        failure.at(&machine)
    });
    let failed = DeploymentError::all(failures).err();
    let updated = |machine: &Machine| Some((machine.id.clone(), state.condition(machine.id.name())?.updated.clone().filter(|update| window.is_none_or(|window| update.at >= window.opens))?));
    let report = MaintenanceReport {
        environment: environment.clone(),
        window,
        hosts: named.machines.iter().filter_map(updated).collect(),
        pending: named.machines.iter().find(|machine| matches!(open(&state, machine), Some(Work::MachineChange(MachineChange::Update)))).map(|machine| machine.id.clone()),
        deferred,
    };
    Ok((report, failed))
}

// --- [RECORDS]

async fn record(claim: &Claim, machine: &Machine, outcome: UpdateOutcome) -> Result<(), DeploymentError> {
    let updated = claim.state().hosts.get(&machine.id).map(|host_key| HostUpdate { host_key: host_key.clone(), at: Timestamp::now(), outcome });
    let recording = claim.update(|draft| {
        draft.conditions.entry(machine.id.clone()).or_default().updated = updated;
        Ok(())
    });
    recording.await
}

const fn is_running(status: &ServiceStatus) -> bool { matches!((status.active, status.process), (Some(ActiveState::Active), ProcessState::Running { .. })) }

fn is_recorded(state: &Snapshot, machine: &Machine) -> bool {
    let applied = state.declared.iter().flat_map(|applied| &applied.machines).find(|applied| applied.id == machine.id);
    let is_current = applied.is_some_and(|applied| (&applied.capacity, &applied.connection, &applied.origin) == (&machine.capacity, &machine.connection, &machine.origin));
    is_current && state.hosts.contains_key(&machine.id)
}

fn is_builder(state: &Snapshot, machine: &Machine) -> bool {
    let current = state.record(&operation(machine)).and_then(|record| record.current.as_ref());
    current.is_some_and(|request| matches!(request.work, Work::MachineAddition(MachineAddition::Build { .. })))
}
