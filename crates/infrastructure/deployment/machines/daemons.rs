use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use validated::Validated;
use zirbana::app::process::Ready;
use zirbana::daemon::{Binary, CommandLine, Daemon, Program, Supervision};
use zirbana::decoding::read;
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::names::{Name, VariableName};
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::schedule::Schedule;
use zirbana::values::ProgramValue;
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_provisioning::execution::Outputs;
use zirbana_service_manager::plan::{Difference, Plan};
use zirbana_service_manager::supervision::{Limits, Logs, Restart, Scope, Start, Stop};
use zirbana_service_manager::{Field, Folders, Observation, Readiness, Service, ServiceError, ServiceId, ServiceManager, readiness};

use super::bootstrap::engine_path;
use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use crate::values::{Values, deferred, environment};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const UNIT: &str = "unit";
const VARIABLES: &str = "variables";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Located {
    pub(crate) daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>,
    pub(crate) failures: BTreeMap<Address, DeploymentError>,
}

impl Located {
    pub(crate) fn complete(self) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, DeploymentError> { DeploymentError::all(self.failures.into_values()).map(|()| self.daemons) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

pub(crate) fn service_name(word: &str) -> String { format!("{RESOURCE_PREFIX}{word}") }

#[must_use]
pub fn service_prefix(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.") }

#[must_use]
pub fn manager(machine: Machine, home: &Path) -> ServiceManager {
    let folders = |engine_home: EngineHome<'_>| {
        let [state, logs, engine] = [Directory::Daemons, Directory::Logs, Directory::Engine].map(|directory| engine_home.path(Location::Directory(directory)));
        Folders { working: engine_home.path(Location::Data), state, programs: engine.with_file_name(Directory::Daemons.to_string()), logs }
    };
    ServiceManager::new(machine, home.to_owned(), folders(EngineHome::User(home)), folders(EngineHome::System))
}

// --- [SELECTION]

pub(crate) fn related<Keep: Clone>(daemons: &[Daemon<Keep, Scope, Id<{ Kind::Machine }>>], machine: &Id<{ Kind::Machine }>, includes: impl Fn(&Address) -> bool) -> Vec<Daemon<Keep, Scope>> {
    let mut here = daemons.iter().filter(|daemon| daemon.on == *machine).map(|daemon| (&daemon.id, daemon)).collect::<BTreeMap<_, _>>();
    let mut pending = here.keys().copied().filter(|id| includes(&Address::from(*id))).collect::<BTreeSet<_>>();
    core::iter::from_fn(|| {
        let daemon = here.remove(pending.pop_first()?)?;
        pending.extend(daemon.after.iter().filter(|id| here.contains_key(*id)));
        Some(Daemon { on: (), ..daemon.clone() })
    })
    .collect()
}

// --- [CONVERSION]

#[must_use]
pub fn service(prefix: &str, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, home: &Path, root: &Path) -> Service {
    let Daemon { id, command: CommandLine { program, arguments }, binary, scope, env, cwd, user, limits, after, logs, keep, schedule, .. } = daemon;
    let Supervision { start, restart, attempts, ready, stop } = keep;
    let name = format!("{prefix}{}", id.name());
    let readiness = ready.as_ref().map(|ready| match ready {
        zirbana::daemon::Readiness::Notify => Readiness::Notify { within: Ready::within().into() },
        zirbana::daemon::Readiness::Probe(ready @ Ready { probe, within }) => {
            let engine = engine_path(EngineHome::new(*scope, home));
            let runner = [engine.display().to_string(), "internal".to_owned(), "ready".to_owned(), name.clone(), serde_json::to_string(ready).unwrap_or_default()];
            Readiness::Check { check: probe.into(), within: (*within).into(), runner: runner.into() }
        }
    });
    Service {
        id: ServiceId::new(name, *scope),
        program: program.as_ref().to_owned(),
        arguments: arguments.clone(),
        upload: match binary {
            Binary::File(source) => Some(root.join(source)),
            Binary::Present => None,
        },
        environment: env
            .iter()
            .filter_map(|(key, value)| match value {
                ProgramValue::Text(value) => Some((key.to_string(), value.clone())),
                _ => None,
            })
            .collect(),
        working_directory: cwd.as_ref().map(|folder| PathBuf::from(AsRef::<str>::as_ref(folder))),
        user: user.as_ref().map(ToString::to_string),
        limits: Limits { memory: limits.memory.map(|size| size.0), ..*limits },
        logs: logs.map(|logs| Logs { max_size: logs.max_size.0, ..logs }),
        after: after.iter().map(|before| format!("{prefix}{}", before.name())).collect(),
        start: *start,
        restart: *restart,
        stopped: schedule.is_some(),
        attempts: *attempts,
        readiness,
        stop: Stop { within: stop.within.into(), ..*stop },
        ..
    }
}

pub(crate) fn configured(
    prefix: &str,
    daemons: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>],
    home: &Path,
    root: &Path,
    values: Values<'_>,
    includes: impl Fn(&Address) -> bool,
) -> (Vec<Service>, Vec<(Address, DeploymentError)>) {
    let declared = daemons.iter().map(|daemon| {
        let address = Address::from(&daemon.id);
        let service = service(prefix, daemon, home, root);
        let fixed = daemon.env.iter().filter(|(_, value)| !deferred([*value]));
        match includes(&address).then(|| values.fixed(&address, fixed)) {
            Some(Ok(values)) => (Service { environment: environment(values), ..service }, None),
            Some(Err(error)) => (service, Some((address, error))),
            None => (service, None),
        }
    });
    let (wanted, failures): (Vec<_>, Vec<_>) = declared.unzip();
    (wanted, failures.into_iter().flatten().collect())
}

pub async fn wait_ready(name: &str, Ready { probe, within }: &Ready<NonZero<u16>>) -> Result<(), DeploymentError> {
    let expected = Readiness::Check { check: probe.into(), within: (*within).into(), runner: Vec::new() };
    Ok(readiness::wait(&Machine::Local, Scope::User, name, &expected).await?)
}

pub(crate) fn refused(failures: NEVec<ServiceError>, prefix: &str, environment: Option<&Name>) -> DeploymentError {
    let translate = |failure: &ServiceError| {
        let ServiceError::Unsupported { service, field, manager, found } = failure else { return None };
        let field: &[&str] = match field {
            Field::WorkingDirectory => &["cwd"],
            Field::User => &["user"],
            Field::Environment => &["env"],
            Field::After => &["after"],
            Field::OpenFiles => &["limits", "files"],
            _ => return None,
        };
        let at = Site::from(Segment::Daemon(service.strip_prefix(prefix)?.parse().ok()?)).keys(field);
        Some(at.refuse(format!("{manager} cannot honor `{found}`")))
    };
    let refusals = failures.iter().map(translate).collect::<Option<Vec<_>>>().and_then(NEVec::try_from_vec);
    refusals.map_or_else(|| failures.into(), |refusals| DeploymentError::Refused { refusals, environment: environment.cloned() })
}

// --- [PROGRAMS]

pub(crate) async fn located(
    machine: &Machine,
    folders: &OsStr,
    daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>,
    environment: Option<&Name>,
    bound: NonZero<usize>,
) -> Result<Located, DeploymentError> {
    let bare = daemons.iter().filter(|daemon| matches!(daemon.binary, Binary::Present)).filter_map(|daemon| Some((daemon.scope, [daemon.command.program.bare()?])));
    let searched = stream::iter(grouped::<_, _, BTreeSet<&str>>(bare)).map(async |(scope, names)| {
        let found = machine.find_programs(folders, names, scope.into()).await.map_err(ServiceError::from)?;
        Ok::<_, DeploymentError>((scope, found))
    });
    let (found, failed): (BTreeMap<_, _>, Vec<_>) = searched.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    DeploymentError::all(failed)?;
    let find = |scope, program: &str| found.get(&scope)?.get(program).map(PathBuf::as_path);
    let (daemons, refusals): (Vec<_>, Vec<_>) = daemons.into_iter().map(|daemon| resolve(daemon, find)).unzip();
    let failures = daemons
        .iter()
        .zip(refusals)
        .filter_map(|(daemon, refusal)| {
            let error = DeploymentError::Refused { refusals: NEVec::new(refusal?), environment: environment.cloned() };
            Some((Address::from(&daemon.id), error))
        })
        .collect();
    Ok(Located { daemons, failures })
}

pub fn resolve_programs(
    daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>,
    found: &BTreeMap<(Scope, String), PathBuf>,
) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, NEVec<Refusal>> {
    let find = |scope, program: &str| found.get(&(scope, program.to_owned())).map(PathBuf::as_path);
    daemons
        .into_iter()
        .map(|daemon| {
            let (daemon, refusal) = resolve(daemon, find);
            refusal.map_or(Ok(daemon), Err)
        })
        .collect::<Validated<_, Refusal>>()
        .ok()
}

fn resolve<'path, Keep>(daemon: Daemon<Keep, Scope>, find: impl FnOnce(Scope, &str) -> Option<&'path Path>) -> (Daemon<Keep, Scope>, Option<Refusal>) {
    let Some(bare) = daemon.command.program.bare().filter(|_| matches!(daemon.binary, Binary::Present)) else { return (daemon, None) };
    let absolute = || {
        let path = find(daemon.scope, bare).ok_or_else(|| format!("no `{bare}` is on the search path of its host"))?;
        let path = path.to_str().ok_or_else(|| format!("`{}` is not UTF-8 text", path.display()))?;
        let located = path.parse::<Program>().map_err(|invalid| invalid.to_string())?;
        Some(located).filter(|located| located.bare().is_none()).ok_or_else(|| format!("`{path}` is no path from `/`"))
    };
    match absolute() {
        Ok(program) => (Daemon { command: CommandLine { program, ..daemon.command }, ..daemon }, None),
        Err(reason) => {
            let refusal = Site::from(&daemon.id).key("command").index(0).refuse(reason);
            (daemon, Some(refusal))
        }
    }
}

// --- [MACHINES]

pub(crate) async fn planned(manager: &ServiceManager, prefix: &str, services: &[Service]) -> Result<(Observation, Plan), NEVec<ServiceError>> {
    let observed = manager.observe(prefix, services).await?;
    let plan = manager.plan(prefix, services, &observed)?;
    Ok((observed, plan))
}

pub(crate) async fn supervise(
    manager: &ServiceManager,
    prefix: &str,
    environment: Option<&Name>,
    services: &[Service],
    is_included: &dyn Fn(&Id<{ Kind::Daemon }>) -> bool,
    bound: NonZero<usize>,
) -> Result<(), DeploymentError> {
    let concerns = |service: &ServiceId| service.name.strip_prefix(prefix).and_then(|name| Id::parse_name(name).ok()).is_some_and(|daemon| is_included(&daemon));
    let reconciled = async {
        manager.recover_selected(prefix, bound, concerns).await?;
        manager.apply(&planned(manager, prefix, services).await?.1.of(concerns), bound).await
    };
    reconciled.await.map_err(|failures| refused(failures, prefix, environment))
}

pub(crate) fn outputs(
    manager: &ServiceManager,
    service: &Service,
    machine: Option<&Name>,
    schedule: Option<(Schedule, Option<Duration>)>,
    previous: Option<&Outputs>,
) -> Result<Outputs, DeploymentError> {
    let scheduled = schedule.map(|(schedule, timeout)| crate::workloads::Registration::daemon(manager, machine.cloned(), schedule, timeout, service).and_then(|held| held.outputs(previous)));
    let process = match service.start {
        _ if service.stopped => Some("stopped"),
        Start::Manual => None,
        Start::Boot | Start::Login => Some("running"),
    };
    let status = [
        (Difference::Enablement.to_string(), Value::Bool(service.start != Start::Manual)),
        (Difference::Loaded.to_string(), Value::Bool(true)),
        (Difference::Interrupted.to_string(), Value::Bool(false)),
    ];
    let settings = manager.settings(service)?;
    let fields = settings.fields.into_iter().map(|(field, entries)| (field, Value::from(entries)));
    let unit = fields.chain(status).chain(process.map(|state| (Difference::Process.to_string(), Value::from(state))));
    let outputs = scheduled.transpose()?.unwrap_or_default().with(UNIT, &unit.collect::<BTreeMap<_, _>>())?;
    Ok(outputs.with_secret(VARIABLES, serde_json::to_string(&settings.variables)?.into()))
}

pub(crate) fn variables(outputs: Option<&Outputs>) -> Result<Option<BTreeMap<String, [u8; 32]>>, DeploymentError> {
    Ok(outputs.and_then(|outputs| outputs.secrets.get(VARIABLES)).map(|secret| read(secret.expose_secret().as_bytes())).transpose()?)
}

pub(crate) async fn supervise_bound(
    manager: &ServiceManager,
    prefix: &str,
    environment: Option<&Name>,
    mut services: Vec<Service>,
    (name, schedule, previous, machine): (&Name, Option<(Schedule, Option<Duration>)>, Option<&Outputs>, Option<&Name>),
    values: BTreeMap<VariableName, SecretString>,
    bound: NonZero<usize>,
) -> Result<Outputs, DeploymentError> {
    let unit = format!("{prefix}{name}");
    let current = services.iter_mut().find(|service| service.id.name == unit).ok_or_else(|| DeploymentError::Destination { name: unit, reason: "is no longer declared".to_owned() })?;
    current.environment = crate::values::environment(values);
    let registered = outputs(manager, current, machine, schedule, previous)?;
    supervise(manager, prefix, environment, &services, &|daemon| daemon.name() == name, bound).await?;
    Ok(registered)
}
