use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use validated::Validated;
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Signal, Start, Supervision};
use zirbana::daemon::{Binary, CommandLine, Daemon, Limits, Program, Scope};
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Segment};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{self, Check};
use zirbana_service_manager::{Folders, Observation, Readiness, Service, ServiceError, ServiceId, ServiceManager, readiness};

use super::bootstrap::engine_path;
use crate::DeploymentError;
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};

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

pub(crate) const fn scope_of(scope: Scope) -> supervision::Scope {
    match scope {
        Scope::User => supervision::Scope::User,
        Scope::System => supervision::Scope::System,
    }
}

// --- [CONVERSION]

#[must_use]
pub fn service(prefix: &str, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, home: &Path, root: &Path) -> Service {
    let Daemon { id, command: CommandLine { program, arguments }, binary, scope, env, cwd, user, limits: Limits { memory, cpus, files }, after, logs, keep, on: (), origin: _, options: _ } = daemon;
    let Supervision { start, restart, attempts, ready, stop } = keep;
    let name = format!("{prefix}{}", id.name());
    let readiness = ready.as_ref().map(|ready| match ready {
        Ready::Notify => Readiness::Notify { within: Ready::within().into() },
        Ready::Probe { probe, within } => {
            let engine = engine_path(EngineHome::new(*scope, home));
            let runner = [engine.display().to_string(), "internal".to_owned(), "ready".to_owned(), name.clone(), serde_json::to_string(ready).unwrap_or_default()];
            Readiness::Check { check: check(probe), within: (*within).into(), runner: runner.into() }
        }
    });
    Service {
        id: ServiceId::new(name, scope_of(*scope)),
        program: program.as_ref().to_owned(),
        arguments: arguments.clone(),
        upload: match binary {
            Binary::File(source) => Some(root.join(source)),
            Binary::Present => None,
        },
        environment: env.iter().map(|(key, value)| (key.to_string(), value.clone())).collect(),
        working_directory: cwd.as_ref().map(|folder| PathBuf::from(AsRef::<str>::as_ref(folder))),
        user: user.as_ref().map(ToString::to_string),
        limits: supervision::Limits { memory: memory.map(|size| size.0), cpus: *cpus, files: *files },
        logs: logs.map(|logs| supervision::Logs { max_size: logs.max_size.0, max_files: logs.max_files }),
        after: after.iter().map(|before| format!("{prefix}{}", before.name())).collect(),
        start: match start {
            Start::Boot => supervision::Start::Boot,
            Start::Login => supervision::Start::Login,
            Start::Manual => supervision::Start::Manual,
        },
        restart: match restart {
            Restart::Never => supervision::Restart::Never,
            Restart::OnFailure => supervision::Restart::OnFailure,
            Restart::Always => supervision::Restart::Always,
        },
        attempts: match attempts {
            Attempts::Unlimited => supervision::Attempts::Unlimited,
            Attempts::Count(count) => supervision::Attempts::Count(*count),
        },
        readiness,
        stop: supervision::Stop { signal: stop.signal.map(signal_of), within: stop.within.into() },
        ..
    }
}

fn check(probe: &Probe<NonZero<u16>>) -> Check {
    match probe {
        Probe::Tcp(port) => Check::Tcp(*port),
        Probe::Http(Http { port, path }) => Check::Http { port: *port, path: path.to_string() },
        Probe::Exec(command) => Check::Command(command.clone()),
    }
}

pub async fn wait_ready(name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), DeploymentError> {
    match ready {
        Ready::Notify => Ok(()),
        Ready::Probe { probe, within } => {
            let expected = Readiness::Check { check: check(probe), within: (*within).into(), runner: Vec::new() };
            Ok(readiness::wait(&Machine::Local, supervision::Scope::User, name, &expected).await?)
        }
    }
}

const fn signal_of(signal: Signal) -> supervision::Signal {
    match signal {
        Signal::Hup => supervision::Signal::Hup,
        Signal::Int => supervision::Signal::Int,
        Signal::Quit => supervision::Signal::Quit,
        Signal::Kill => supervision::Signal::Kill,
        Signal::Usr1 => supervision::Signal::Usr1,
        Signal::Usr2 => supervision::Signal::Usr2,
        Signal::Term => supervision::Signal::Term,
        Signal::Winch => supervision::Signal::Winch,
    }
}

pub(crate) fn refused(failures: NEVec<ServiceError>, prefix: &str, environment: Option<&Name>) -> DeploymentError {
    let translate = |failure: &ServiceError| {
        let ServiceError::Unsupported { service, field, manager, found } = failure else { return None };
        let at = Site::from(Segment::Daemon(service.strip_prefix(prefix)?.parse().ok()?));
        let at = match field {
            zirbana_service_manager::Field::WorkingDirectory => at.key("cwd"),
            zirbana_service_manager::Field::User => at.key("user"),
            zirbana_service_manager::Field::Environment => at.key("env"),
            zirbana_service_manager::Field::After => at.key("after"),
            zirbana_service_manager::Field::OpenFiles => at.keys(&["limits", "files"]),
            _ => return None,
        };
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
) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, DeploymentError> {
    let bare = daemons.iter().filter(|daemon| matches!(daemon.binary, Binary::Present)).filter_map(|daemon| Some((daemon.scope, [daemon.command.program.bare()?.to_owned()])));
    let searched = stream::iter(grouped::<_, _, BTreeSet<_>>(bare)).map(async |(scope, names)| {
        let found = machine.find_programs(folders, names, scope_of(scope).into()).await.map_err(ServiceError::from)?;
        Ok::<_, ServiceError>(found.into_iter().map(move |(name, path)| ((scope, name), path)).collect::<Vec<_>>())
    });
    let found = searched.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
    resolve_programs(daemons, &found.into_iter().flatten().collect()).map_err(|refusals| DeploymentError::Refused { refusals, environment: environment.cloned() })
}

pub fn resolve_programs(
    daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>,
    found: &BTreeMap<(Scope, String), PathBuf>,
) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, NEVec<Refusal>> {
    let resolve = |daemon: &Daemon<_, Scope>, program: &str| {
        let answered = found.get(&(daemon.scope, program.to_owned())).ok_or_else(|| format!("no `{program}` is on the search path of its host"))?;
        let path = answered.to_str().ok_or_else(|| format!("`{}` is not UTF-8 text", answered.display()))?;
        path.parse::<Program>().map_err(|invalid| invalid.to_string()).and_then(|absolute| absolute.bare().is_none().then_some(absolute.clone()).ok_or_else(|| format!("`{path}` is no path from `/`")))
    };
    let (located, refused): (Vec<_>, Vec<_>) = daemons
        .into_iter()
        .map(|daemon| match (daemon.command.program.bare(), &daemon.binary) {
            (Some(program), Binary::Present) => match resolve(&daemon, program) {
                Ok(absolute) => Ok(Daemon { command: CommandLine { program: absolute, ..daemon.command }, ..daemon }),
                Err(reason) => Err(Site::from(&daemon.id).key("command").index(0).refuse(reason)),
            },
            (_, _) => Ok(daemon),
        })
        .partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(located), Err)
}

// --- [MACHINES]

pub(crate) async fn planned(manager: &ServiceManager, prefix: &str, services: &[Service]) -> Result<(Observation, Plan), NEVec<ServiceError>> {
    let observed = manager.observe(prefix, services).await?;
    let plan = manager.plan(prefix, services, &observed)?;
    Ok((observed, plan))
}

pub(crate) async fn supervise(
    manager: &ServiceManager,
    root: &Path,
    project: &Project,
    environment: Option<&Name>,
    daemons: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>],
    is_included: &dyn Fn(&Id<{ Kind::Daemon }>) -> bool,
    bound: NonZero<usize>,
) -> Result<(), DeploymentError> {
    let prefix = service_prefix(project);
    let services = daemons.iter().map(|daemon| service(&prefix, daemon, &manager.home, root)).collect::<Vec<_>>();
    let concerns = |service: &ServiceId| service.name.strip_prefix(&prefix).and_then(|name| Id::parse_name(name).ok()).is_some_and(|daemon| is_included(&daemon));
    let reconciled = async {
        manager.recover(&prefix, bound).await?;
        manager.apply(&planned(manager, &prefix, &services).await?.1.of(concerns), bound).await
    };
    reconciled.await.map_err(|failures| refused(failures, &prefix, environment))
}
