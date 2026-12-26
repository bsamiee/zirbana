use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bollard::models::{ContainerCreateBody, RestartPolicy, RestartPolicyNameEnum};
use jiff::Timestamp;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::App;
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
use crate::state::Snapshot;

mod execution;
mod journal;

pub(crate) use execution::{Local, TimedContainer, drive_local, pause, retire, start, tick};
pub(crate) use journal::{history, identities, pending, rename, reset, running, share, transfer};

const WORKLOAD: &str = "workload";
const APP_WORKLOADS: &str = "workloads";

pub(crate) fn recorded(state: &Snapshot, address: &Address) -> bool { state.record(address).and_then(|held| held.outputs()).is_some_and(|outputs| outputs.secrets.contains_key(WORKLOAD)) }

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
#[serde(rename_all = "camelCase")]
pub enum Skip {
    #[display("missed")]
    Missed,
    #[display("overlap")]
    Overlap,
    #[display("removed")]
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
        match &self.status {
            Status::Queued => writeln!(out, " · queued"),
            Status::Starting { sent } => writeln!(out, " · awaiting confirmation of start at {sent}"),
            Status::Running { began, stopping: false } => writeln!(out, " · running since {began}"),
            Status::Running { stopping: true, .. } => writeln!(out, " · stopping after its time limit"),
            Status::Skipped { reason } => writeln!(out, " · skipped ({reason})"),
            Status::Unknown { reason, output } => {
                writeln!(out, " · outcome unknown ({reason})")?;
                output.iter().filter(|output| !output.is_empty()).try_for_each(|output| writeln!(out, "{output}"))
            }
            Status::Exited { ended, code, signal, timed_out, output, reason } => {
                write!(out, " · ended at {ended}")?;
                code.iter().try_for_each(|code| write!(out, " · exit {code}"))?;
                signal.iter().try_for_each(|signal| write!(out, " · signal {signal}"))?;
                timed_out.then(|| write!(out, " · timed out")).transpose()?;
                reason.iter().try_for_each(|reason| write!(out, " · {reason}"))?;
                writeln!(out)?;
                output.iter().filter(|output| !output.is_empty()).try_for_each(|output| writeln!(out, "{output}"))
            }
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Registration {
    registered: Timestamp,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    credentials: BTreeSet<crate::rotation::Generation>,
    pub machine: Option<Name>,
    pub schedule: Option<Schedule>,
    pub timeout: Option<Duration>,
    executable: Executable,
}

impl Rename for Registration {
    fn renamed(self, renames: &Renames) -> Self { Self { machine: self.machine.map(|name| renames.name::<{ Kind::Machine }>(name)), ..self } }
}

#[derive(Clone, Serialize, Deserialize)]
enum Executable {
    Container(Box<Container>),
    Daemon(Daemon),
}

#[derive(Clone, Serialize, Deserialize)]
struct Container {
    image: String,
    digest: Digest,
    credential: Option<RegistryCredential>,
    body: ContainerCreateBody,
    uploads: Vec<File>,
    existing_volumes: BTreeSet<String>,
}

#[serde_with::serde_as]
#[derive(Clone, Serialize, Deserialize)]
enum RegistryCredential {
    Password(String, #[serde_as(serialize_as = "Exposed")] SecretString),
    Identity(#[serde_as(serialize_as = "Exposed")] SecretString),
}

impl From<Credential> for RegistryCredential {
    fn from(credential: Credential) -> Self {
        match credential {
            Credential::Password(user, secret) => Self::Password(user, secret),
            Credential::Identity(secret) => Self::Identity(secret),
        }
    }
}

impl From<RegistryCredential> for Credential {
    fn from(credential: RegistryCredential) -> Self {
        match credential {
            RegistryCredential::Password(user, secret) => Self::Password(user, secret),
            RegistryCredential::Identity(secret) => Self::Identity(secret),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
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
    arguments: Vec<String>,
    environment: BTreeMap<String, String>,
    working_directory: PathBuf,
    user: Option<String>,
    limits: Limits,
    after: BTreeSet<String>,
    logs: Option<Logs>,
    stop: Stop,
}

impl Registration {
    pub(crate) fn container(machine: Option<Name>, schedule: Option<Schedule>, timeout: Option<Duration>, spec: ContainerSpec) -> Self {
        let ContainerSpec { image, mut body, uploads, existing_volumes, .. } = spec;
        let host = body.host_config.get_or_insert_default();
        host.restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() });
        body.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(|endpoints| endpoints.values_mut())).for_each(|endpoint| endpoint.aliases = None);
        let uploads = uploads.into_iter().map(|Upload { path, mode, uid, gid, bytes, .. }| File { path, mode, uid, gid, bytes: bytes.expose_secret().to_vec() }).collect();
        let PinnedImage { reference, digest, credential } = image;
        let executable = Executable::Container(Box::new(Container { image: reference, digest, credential: credential.map(Into::into), body, uploads, existing_volumes }));
        Self { registered: Timestamp::now(), credentials: BTreeSet::new(), machine, schedule, timeout, executable }
    }

    pub(crate) fn daemon(services: &ServiceManager, machine: Option<Name>, schedule: Schedule, timeout: Option<Duration>, service: &Service) -> Result<Self, DeploymentError> {
        let Service { id, arguments, environment, working_directory, user, limits, logs, stop, after, .. } = service;
        let working_directory = working_directory.clone().unwrap_or_else(|| services.folders(id.scope).working.clone());
        let program = services.program_path(service)?;
        let executable = Executable::Daemon(Daemon {
            scope: id.scope,
            program,
            uploaded: service.upload.is_some(),
            arguments: arguments.clone(),
            environment: environment.clone(),
            working_directory,
            user: user.clone(),
            limits: *limits,
            after: after.clone(),
            logs: *logs,
            stop: *stop,
        });
        Ok(Self { registered: Timestamp::now(), credentials: BTreeSet::new(), machine, schedule: Some(schedule), timeout, executable })
    }

    fn activate(self, previous: Option<&Self>, now: Timestamp) -> Self {
        let current = self.schedule.as_ref().map(|rule| &rule.cron);
        let continuing = previous.filter(|held| held.schedule.as_ref().map(|rule| &rule.cron) == current);
        Self { registered: continuing.map_or(now, |held| held.registered), ..self }
    }

    pub(crate) fn outputs(self, previous: Option<&Outputs>) -> Result<Outputs, DeploymentError> {
        let held = previous.and_then(|outputs| outputs.secrets.get(WORKLOAD));
        let held = held.map(|stored| zirbana::decoding::read(stored.expose_secret().as_bytes())).transpose()?;
        let now = self.registered;
        let registration = self.activate(held.as_ref(), now);
        Ok(Outputs::default().with_secret(WORKLOAD, encoded(&registration)?))
    }
}

impl Container {
    fn spec(&self, project: &Project, name: String) -> ContainerSpec {
        let uploads = self.uploads.iter().map(|File { path, mode, uid, gid, bytes }| Upload { path: path.clone(), mode: *mode, uid: *uid, gid: *gid, bytes: bytes.clone().into(), .. });
        let mut body = self.body.clone();
        body.labels = Some([(project.namespace.key(Label::Invocation), name.clone())].into());
        let image = PinnedImage { reference: self.image.clone(), digest: self.digest.clone(), credential: self.credential.clone().map(Into::into) };
        ContainerSpec { project: project.clone(), identity: name.clone(), name, image, body, uploads: uploads.collect(), existing_volumes: self.existing_volumes.clone(), .. }
    }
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

pub(crate) fn app_workloads(app: &App, state: &Snapshot, outputs: Outputs) -> Result<Outputs, DeploymentError> {
    let owner = Address::from(&app.id);
    let previous = state.record(&owner.child(Segment::Release)).and_then(|held| held.outputs()).and_then(|held| held.secrets.get(APP_WORKLOADS));
    let previous = previous.map(|held| zirbana::decoding::read::<BTreeMap<Name, Registration>>(held.expose_secret().as_bytes())).transpose()?.unwrap_or_default();
    let now = Timestamp::now();
    let deferred = app.processes().filter(|(_, process)| process.run.is_deferred());
    let configurations = deferred
        .filter_map(|(name, _)| {
            let held = state.record(&owner.child(Segment::Process(name.clone())))?;
            let configuration = held.outputs()?.secrets.get(WORKLOAD)?;
            Some(zirbana::decoding::read::<Registration>(configuration.expose_secret().as_bytes()).map(|stated| (name, stated.activate(previous.get(name), now))))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let registered = (!configurations.is_empty()).then(|| encoded(&configurations)).transpose()?;
    Ok(match registered {
        Some(secret) => outputs.with_secret(APP_WORKLOADS, secret),
        None => outputs,
    })
}

fn encoded(configuration: &impl Serialize) -> Result<SecretString, serde_json::Error> {
    let mut value = serde_json::to_value(configuration)?;
    value.sort_all_objects();
    Ok(serde_json::to_string(&value)?.into())
}

pub(crate) fn rename_registrations(address: &Address, outputs: &mut Outputs, renames: &Renames) -> Result<(), StateFailure> {
    if !renames.affects(&[Kind::Machine]) {
        return Ok(());
    }
    let unread = |at| move |source| StateFailure::Unread { at: format!("`{at}` of `{address}`"), source: Box::new(source) };
    match address.segments() {
        [Segment::App(_), Segment::Release] => outputs.secrets.get_mut(APP_WORKLOADS).into_iter().try_for_each(|stored| {
            let held = zirbana::decoding::read::<BTreeMap<Name, Registration>>(stored.expose_secret().as_bytes()).map_err(unread(APP_WORKLOADS))?;
            *stored = encoded(&held.renamed(renames))?;
            Ok(())
        }),
        [Segment::App(_), Segment::Process(_)] | [Segment::Container(_) | Segment::Daemon(_)] => outputs.secrets.get_mut(WORKLOAD).into_iter().try_for_each(|stored| {
            let held = zirbana::decoding::read::<Registration>(stored.expose_secret().as_bytes()).map_err(unread(WORKLOAD))?;
            *stored = encoded(&held.renamed(renames))?;
            Ok(())
        }),
        _ => Ok(()),
    }
}

fn registrations(state: &Snapshot, named: bool) -> Result<BTreeMap<Address, Registration>, DeploymentError> {
    let mut registered = BTreeMap::new();
    for (address, held) in &state.records {
        let (Some(outputs), Some(standing)) = (held.outputs(), held.standing.as_ref()) else { continue };
        match address.segments() {
            [Segment::App(owner), Segment::Release] if named => {
                let Some(secret) = outputs.secrets.get(APP_WORKLOADS) else { continue };
                let app = Address::from(Segment::App(owner.clone()));
                let processes = zirbana::decoding::read::<BTreeMap<Name, Registration>>(secret.expose_secret().as_bytes())?;
                let credentials = crate::rotation::Generation::of(&standing.work)?;
                registered.extend(processes.into_iter().map(|(name, process)| (app.child(Segment::Process(name)), Registration { credentials: credentials.clone(), ..process })));
            }
            [Segment::Container(_) | Segment::Daemon(_)] | [Segment::App(_), Segment::Process(_)] if !named || address.kind() != Kind::Process => {
                let Some(secret) = outputs.secrets.get(WORKLOAD) else { continue };
                let stated = zirbana::decoding::read::<Registration>(secret.expose_secret().as_bytes())?;
                let credentials = crate::rotation::Generation::of(&standing.work)?;
                registered.insert(address.clone(), Registration { credentials, ..stated });
            }
            _ => (),
        }
    }
    Ok(registered)
}
const OUTPUT_BYTES: NonZero<usize> = NonZero::new(32 * 1024).unwrap();
const OUTPUT_LINES: usize = 1_000;
