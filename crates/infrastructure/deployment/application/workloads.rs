use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::{Either, process_results};
use jiff::Timestamp;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::schedule::Schedule;
use zirbana_docker::{ContainerSpec, containers::Provenance};
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::{Activation, Service, ServiceId, ServiceManager};
use zirbana_state::StateFailure;

use crate::DeploymentError;
use crate::errors::refused;
use crate::rotation::Generation;
use crate::state::Snapshot;

// --- [MODULES] -------------------------------------------------------------------------

mod command;
mod execution;
mod journal;

// --- [VALUES] --------------------------------------------------------------------------

const APP_WORKLOADS: &str = "workloads";
const OUTPUT_BYTES: NonZero<usize> = NonZero::new(32 * 1024).unwrap();
const OUTPUT_LINES: usize = 1_000;
const WORKLOAD: &str = "workload";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [INVOCATIONS]

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadRun {
    pub id: Uuid,
    pub workload: Address,
    pub machine: Option<Name>,
    #[schemars(with = "String")]
    pub requested: Timestamp,
    #[schemars(with = "Option<String>")]
    pub due: Option<Timestamp>,
    pub status: Status,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Status {
    Queued,
    Starting {
        #[schemars(with = "String")]
        sent: Timestamp,
    },
    Running {
        #[schemars(with = "String")]
        began: Timestamp,
        stopping: bool,
    },
    Exited {
        #[schemars(with = "String")]
        ended: Timestamp,
        code: Option<u32>,
        signal: Option<i32>,
        timed_out: bool,
        output: Option<String>,
        reason: Option<String>,
    },
    Skipped {
        reason: Skip,
    },
    Unknown {
        reason: String,
        output: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display(rename_all = "lowercase")]
#[serde(rename_all = "camelCase")]
pub enum Skip {
    Missed,
    Overlap,
    Removed,
    #[display("data recovery")]
    Recovery,
}

impl WorkloadRun {
    const fn pending(&self) -> bool { matches!(self.status, Status::Queued | Status::Starting { .. } | Status::Running { .. }) }
}

impl Rename for WorkloadRun {
    fn renamed(self, renames: &Renames) -> Self { Self { workload: self.workload.renamed(renames), machine: self.machine.map(|name| renames.name::<{ Kind::Machine }>(name)), ..self } }
}

impl fmt::Display for WorkloadRun {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {} at {}", self.workload, self.id, self.due.unwrap_or(self.requested))?;
        self.machine.iter().try_for_each(|machine| write!(out, " on {machine}"))?;
        let captured =
            |writer: &mut fmt::Formatter<'_>, output: Option<&str>| output.filter(|text| !text.is_empty()).map_or(Ok(()), |text| writeln!(writer, "{}", text.strip_suffix('\n').unwrap_or(text)));
        match &self.status {
            Status::Queued => writeln!(out, " · queued"),
            Status::Starting { sent } => writeln!(out, " · awaiting confirmation of start at {sent}"),
            Status::Running { began, stopping: false } => writeln!(out, " · running since {began}"),
            Status::Running { stopping: true, .. } => writeln!(out, " · stopping after its time limit"),
            Status::Skipped { reason } => writeln!(out, " · skipped ({reason})"),
            Status::Unknown { reason, output } => {
                writeln!(out, " · outcome unknown ({reason})")?;
                captured(out, output.as_deref())
            }
            Status::Exited { ended, code, signal, timed_out, output, reason } => {
                write!(out, " · ended at {ended}")?;
                code.iter().try_for_each(|code| write!(out, " · exit {code}"))?;
                signal.iter().try_for_each(|signal| write!(out, " · signal {signal}"))?;
                timed_out.then(|| write!(out, " · timed out")).transpose()?;
                reason.iter().try_for_each(|reason| write!(out, " · {reason}"))?;
                writeln!(out)?;
                captured(out, output.as_deref())
            }
        }
    }
}

// --- [REGISTRATIONS]

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Registration {
    registered: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    credentials: Arc<BTreeSet<Generation>>,
    machine: Option<Name>,
    schedule: Option<Schedule>,
    timeout: Option<Duration>,
    executable: Executable,
}

impl Registration {
    pub(crate) fn container(machine: Option<Name>, schedule: Option<Schedule>, timeout: Option<Duration>, spec: ContainerSpec) -> Self {
        let executable = Executable::Container(Arc::new(ContainerSpec { provenance: Provenance { .. }, ..spec }));
        Self { registered: Timestamp::now(), credentials: Arc::default(), machine, schedule, timeout, executable }
    }

    pub(crate) fn daemon(services: &ServiceManager, machine: Option<Name>, schedule: Schedule, timeout: Option<Duration>, service: &Service) -> Result<Self, DeploymentError> {
        let working_directory = service.working_directory.clone().unwrap_or_else(|| services.folders(service.id.scope).working.clone());
        let program = services.program_path(service)?;
        let configured = Service { program, working_directory: Some(working_directory), upload: None, files: BTreeMap::new(), ..service.clone() };
        let executable = Executable::Daemon(Box::new(Daemon { service: configured, uploaded: service.upload.is_some(), digest: None }));
        Ok(Self { registered: Timestamp::now(), credentials: Arc::default(), machine, schedule: Some(schedule), timeout, executable })
    }

    fn revision(&self) -> Option<&Digest> {
        match &self.executable {
            Executable::Container(spec) => spec.revision.as_ref().map(|revision| &revision.digest),
            Executable::Daemon(_) => None,
        }
    }

    fn activate(self, previous: Option<&Self>, now: Timestamp) -> Self {
        let current = self.schedule.as_ref().map(|rule| &rule.cron);
        let continuing = previous.filter(|held| held.schedule.as_ref().map(|rule| &rule.cron) == current);
        Self { registered: continuing.map_or(now, |held| held.registered), ..self }
    }

    pub(crate) fn outputs(self, previous: Option<&Outputs>) -> Result<Outputs, DeploymentError> {
        let held = decoded(previous, WORKLOAD)?;
        let now = self.registered;
        let registration = self.activate(held.as_ref(), now);
        Ok(Outputs::default().with_secret(WORKLOAD, encoded(&registration)?))
    }
}

impl Rename for Registration {
    fn renamed(self, renames: &Renames) -> Self { Self { machine: self.machine.map(|name| renames.name::<{ Kind::Machine }>(name)), ..self } }
}

#[derive(Clone, Serialize, Deserialize)]
enum Executable {
    Container(#[serde(serialize_with = "ContainerSpec::serialize", deserialize_with = "container")] Arc<ContainerSpec>),
    Daemon(Box<Daemon>),
}

#[derive(Clone, Serialize, Deserialize)]
struct Daemon {
    #[serde(with = "Service")]
    service: Service,
    uploaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<[u8; 32]>,
}

impl Daemon {
    fn run(&self, name: String, timeout: Option<Duration>) -> Service {
        let id = ServiceId::new(name, self.service.id.scope);
        Service { id, start: Activation::OnRequest, runtime_limit: timeout.map(Into::into), retain_exit: true, ..self.service.clone() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn recorded(state: &Snapshot, address: &Address) -> bool { state.record(address).and_then(|held| held.outputs()).is_some_and(|outputs| outputs.secrets.contains_key(WORKLOAD)) }

pub(crate) fn app_workloads(app: &App, state: &Snapshot, outputs: Outputs) -> Result<Outputs, DeploymentError> {
    let mut deferred = app.processes().filter(|(_, process)| process.run.is_deferred()).peekable();
    let Some(_) = deferred.peek() else { return Ok(outputs) };
    let owner = Address::from(&app.id);
    let release = state.record(&owner.child(Segment::Release)).and_then(|record| record.outputs());
    let previous = decoded::<BTreeMap<Name, Registration>>(release, APP_WORKLOADS)?.unwrap_or_default();
    let now = Timestamp::now();
    let configurations = deferred
        .map(|(name, _)| {
            let address = owner.child(Segment::Process(name.clone()));
            let held = state.record(&address).and_then(|record| record.outputs());
            let stated = decoded::<Registration>(held, WORKLOAD)?.ok_or_else(|| refused(&address, "has no recorded workload for this release"))?;
            Ok((name, stated.activate(previous.get(name), now)))
        })
        .collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    Ok(outputs.with_secret(APP_WORKLOADS, encoded(&configurations)?))
}

fn decoded<T: DeserializeOwned>(outputs: Option<&Outputs>, key: &str) -> Result<Option<T>, DeploymentError> {
    Ok(outputs.and_then(|outputs| outputs.secrets.get(key)).map(|secret| read(secret.expose_secret().as_bytes())).transpose()?)
}

fn container<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Arc<ContainerSpec>, D::Error> { ContainerSpec::deserialize(deserializer).map(Arc::new) }

fn encoded(configuration: &impl Serialize) -> Result<SecretString, serde_json::Error> {
    let mut value = serde_json::to_value(configuration)?;
    value.sort_all_objects();
    Ok(serde_json::to_string(&value)?.into())
}

pub(crate) fn rename_registrations(address: &Address, outputs: &mut Outputs, renames: &Renames) -> Result<(), StateFailure> {
    match address.segments() {
        _ if !renames.affects(&[Kind::Machine]) => Ok(()),
        [Segment::App(_), Segment::Release] => rewrite::<BTreeMap<Name, Registration>>(address, outputs, APP_WORKLOADS, renames),
        [Segment::App(_), Segment::Process(_)] | [Segment::Container(_) | Segment::Daemon(_)] => rewrite::<Registration>(address, outputs, WORKLOAD, renames),
        _ => Ok(()),
    }
}

fn rewrite<T: Rename + Serialize + DeserializeOwned>(address: &Address, outputs: &mut Outputs, key: &str, renames: &Renames) -> Result<(), StateFailure> {
    let Some(stored) = outputs.secrets.get_mut(key) else { return Ok(()) };
    let unread = |source| StateFailure::Unread { at: format!("`{key}` of `{address}`"), source: Box::new(source) };
    let held = read::<T>(stored.expose_secret().as_bytes()).map_err(unread)?;
    *stored = encoded(&held.renamed(renames))?;
    Ok(())
}

fn registrations(state: &Snapshot, named: bool) -> Result<BTreeMap<Address, Registration>, DeploymentError> {
    let sources = state.records.iter().filter_map(|(address, held)| {
        let (owner, key) = match address.segments() {
            [Segment::App(owner), Segment::Release] if named => (Some(owner), APP_WORKLOADS),
            [Segment::Container(_) | Segment::Daemon(_)] => (None, WORKLOAD),
            [Segment::App(_), Segment::Process(_)] if !named => (None, WORKLOAD),
            _ => return None,
        };
        let stored = held.outputs()?.secrets.get(key)?;
        Some((address, owner, stored.expose_secret().as_bytes(), &held.current.as_ref()?.work))
    });
    let earliest = state.schedules_from().unwrap_or(Timestamp::MIN);
    let batches = sources.map(|(address, owner, bytes, work)| {
        let credentials = Arc::new(Generation::of(work)?);
        let activated = move |held: Registration, credentials| Registration { registered: held.registered.max(earliest), credentials, ..held };
        Ok(match owner {
            Some(owner) => {
                let processes = read::<BTreeMap<Name, Registration>>(bytes)?;
                let app = Address::from(Segment::App(owner.clone()));
                Either::Left(processes.into_iter().map(move |(name, process)| (app.child(Segment::Process(name)), activated(process, Arc::clone(&credentials)))))
            }
            None => Either::Right(core::iter::once((address.clone(), activated(read(bytes)?, credentials)))),
        })
    });
    process_results(batches, |batches| batches.flatten().collect())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use command::Command;
pub(crate) use execution::{Local, drive_local, history, pause, retire, running_daemons, start, tick, wait_until_ended};
pub(crate) use journal::{identities, pending, rename, reset, revisions, running, share, transfer};
