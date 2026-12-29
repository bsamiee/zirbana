use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, RestartPolicy, RestartPolicyNameEnum};
use itertools::{Either, process_results};
use jiff::Timestamp;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::schedule::Schedule;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::{ContainerSpec, Label, Project};
use zirbana_provisioning::execution::{Exposed, Outputs};
use zirbana_registry::{Credential, PinnedImage};
use zirbana_service_manager::supervision::{Limits, Logs, Scope, Start, Stop};
use zirbana_service_manager::{Service, ServiceId, ServiceManager};
use zirbana_state::StateFailure;

use crate::DeploymentError;
use crate::ownership::WorkloadLabel;
use crate::rotation::Generation;
use crate::state::Snapshot;
use crate::storage::refused;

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
        let ContainerSpec { image, mut body, uploads, existing_volumes, .. } = spec;
        body.host_config.get_or_insert_default().restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() });
        body.networking_config.iter_mut().flat_map(|config| &mut config.endpoints_config).flat_map(|endpoints| endpoints.values_mut()).for_each(|endpoint| endpoint.aliases = None);
        let uploads = uploads.into_iter().map(|Upload { path, mode, uid, gid, bytes, .. }| File { path, mode, uid, gid, bytes: bytes.expose_secret().to_vec() }).collect();
        let PinnedImage { reference, digest, credential } = image;
        let executable = Executable::Container(Arc::new(Container { image: reference, digest, credential: credential.map(RegistryCredential), body, uploads, existing_volumes }));
        Self { registered: Timestamp::now(), credentials: Arc::default(), machine, schedule, timeout, executable }
    }

    pub(crate) fn daemon(services: &ServiceManager, machine: Option<Name>, schedule: Schedule, timeout: Option<Duration>, service: &Service) -> Result<Self, DeploymentError> {
        let Service { id, arguments, environment, working_directory, user, limits, logs, stop, after, .. } = service;
        let working_directory = working_directory.clone().unwrap_or_else(|| services.folders(id.scope).working.clone());
        let program = services.program_path(service)?;
        let executable = Executable::Daemon(Box::new(Daemon {
            scope: id.scope,
            program,
            uploaded: service.upload.is_some(),
            digest: None,
            arguments: arguments.clone(),
            environment: environment.clone(),
            working_directory,
            user: user.clone(),
            limits: *limits,
            after: after.clone(),
            logs: *logs,
            stop: *stop,
        }));
        Ok(Self { registered: Timestamp::now(), credentials: Arc::default(), machine, schedule: Some(schedule), timeout, executable })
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
    Container(Arc<Container>),
    Daemon(Box<Daemon>),
}

#[derive(Serialize, Deserialize)]
struct Container {
    image: String,
    digest: Digest,
    credential: Option<RegistryCredential>,
    body: ContainerCreateBody,
    uploads: Vec<File>,
    existing_volumes: BTreeSet<String>,
}

impl Container {
    fn spec(&self, project: &Project, workload: &Address, name: String) -> ContainerSpec {
        let uploads = self.uploads.iter().map(|File { path, mode, uid, gid, bytes }| Upload { path: path.clone(), mode: *mode, uid: *uid, gid: *gid, bytes: bytes.clone().into(), .. });
        let mut body = self.body.clone();
        body.labels = Some([(project.namespace.key(Label::Invocation), name.clone()), (project.namespace.key(WorkloadLabel::Workload), workload.to_string())].into());
        let image = PinnedImage { reference: self.image.clone(), digest: self.digest.clone(), credential: self.credential.as_ref().map(|held| held.0.clone()) };
        ContainerSpec { project: project.clone(), identity: name.clone(), name, image, body, uploads: uploads.collect(), existing_volumes: self.existing_volumes.clone(), .. }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct RegistryCredential(#[serde(with = "Authentication")] Credential);

#[serde_with::serde_as]
#[derive(Serialize, Deserialize)]
#[serde(remote = "Credential")]
enum Authentication {
    Password(String, #[serde_as(serialize_as = "Exposed")] SecretString),
    Identity(#[serde_as(serialize_as = "Exposed")] SecretString),
}

#[derive(Serialize, Deserialize)]
struct File {
    path: String,
    mode: u32,
    uid: u32,
    gid: u32,
    bytes: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Daemon {
    scope: Scope,
    program: String,
    uploaded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    digest: Option<[u8; 32]>,
    arguments: Vec<String>,
    environment: BTreeMap<String, String>,
    working_directory: PathBuf,
    user: Option<String>,
    limits: Limits,
    after: BTreeSet<String>,
    logs: Option<Logs>,
    stop: Stop,
}

impl Daemon {
    fn service(&self, name: String, timeout: Option<Duration>) -> Service {
        let Self { scope, program, arguments, environment, working_directory, user, limits, after, logs, stop, .. } = self;
        Service {
            id: ServiceId::new(name, *scope),
            program: program.clone(),
            arguments: arguments.clone(),
            environment: environment.clone(),
            working_directory: Some(working_directory.clone()),
            user: user.clone(),
            limits: *limits,
            after: after.clone(),
            logs: *logs,
            start: Start::Manual,
            runtime_limit: timeout.map(Into::into),
            retain_exit: true,
            stop: *stop,
            ..
        }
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
        Some((address, owner, stored.expose_secret().as_bytes(), &held.standing.as_ref()?.work))
    });
    let batches = sources.map(|(address, owner, bytes, work)| {
        let credentials = Arc::new(Generation::of(work)?);
        Ok(match owner {
            Some(owner) => {
                let processes = read::<BTreeMap<Name, Registration>>(bytes)?;
                let app = Address::from(Segment::App(owner.clone()));
                Either::Left(processes.into_iter().map(move |(name, process)| (app.child(Segment::Process(name)), Registration { credentials: Arc::clone(&credentials), ..process })))
            }
            None => Either::Right(core::iter::once((address.clone(), Registration { credentials, ..read::<Registration>(bytes)? }))),
        })
    });
    process_results(batches, |batches| batches.flatten().collect())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use command::Command;
pub(crate) use execution::{Local, drive_local, history, pause, retire, start, tick};
pub(crate) use journal::{identities, pending, rename, reset, running, share, transfer};
