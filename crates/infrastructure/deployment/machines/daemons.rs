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
use zirbana::errors::{Refusal, Site, Subject, grouped};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_service_manager::readiness::{Check, Readiness};
use zirbana_service_manager::{Folders, Manager, Service, ServiceError, ServiceId, ServiceManager, readiness};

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

pub(crate) const fn scope_of(scope: Scope) -> zirbana_service_manager::Scope {
    match scope {
        Scope::User => zirbana_service_manager::Scope::User,
        Scope::System => zirbana_service_manager::Scope::System,
    }
}

// --- [CONVERSION]

#[must_use]
pub fn service(prefix: &str, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, home: &Path, root: &Path) -> Service {
    let Daemon { id, command: CommandLine { program, arguments }, binary, scope, env, cwd, user, limits: Limits { memory, cpus, files }, after, logs: _, keep, on: () } = daemon;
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
        limits: zirbana_service_manager::Limits { memory: memory.map(|size| size.0), cpus: *cpus, open_files: *files },
        after: after.iter().map(|before| format!("{prefix}{}", before.name())).collect(),
        start: match start {
            Start::Boot => zirbana_service_manager::Start::Boot,
            Start::Login => zirbana_service_manager::Start::Login,
            Start::Manual => zirbana_service_manager::Start::Manual,
        },
        restart: match restart {
            Restart::Never => zirbana_service_manager::Restart::Never,
            Restart::OnFailure => zirbana_service_manager::Restart::OnFailure,
            Restart::Always => zirbana_service_manager::Restart::Always,
        },
        attempts: match attempts {
            Attempts::Unlimited => zirbana_service_manager::Attempts::Unlimited,
            Attempts::Count(count) => zirbana_service_manager::Attempts::Count(*count),
        },
        readiness,
        stop: zirbana_service_manager::Stop { signal: stop.signal.map(signal_of), within: stop.within.into() },
    }
}

fn check(probe: &Probe<NonZero<u16>>) -> Check {
    match probe {
        Probe::Tcp(port) => Check::Tcp(*port),
        Probe::Http(Http { port, path }) => Check::Http { port: *port, path: path.to_string() },
        Probe::Exec(command) => Check::Command(command.iter().cloned().collect()),
    }
}

pub async fn wait_ready(name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), DeploymentError> {
    match ready {
        Ready::Notify => Ok(()),
        Ready::Probe { probe, within } => {
            let expected = Readiness::Check { check: check(probe), within: (*within).into(), runner: Vec::new() };
            Ok(readiness::wait(&Machine::Local, zirbana_service_manager::Scope::User, name, &expected).await?)
        }
    }
}

const fn signal_of(signal: Signal) -> zirbana_service_manager::Signal {
    match signal {
        Signal::Hup => zirbana_service_manager::Signal::Hup,
        Signal::Int => zirbana_service_manager::Signal::Int,
        Signal::Quit => zirbana_service_manager::Signal::Quit,
        Signal::Kill => zirbana_service_manager::Signal::Kill,
        Signal::Usr1 => zirbana_service_manager::Signal::Usr1,
        Signal::Usr2 => zirbana_service_manager::Signal::Usr2,
        Signal::Term => zirbana_service_manager::Signal::Term,
        Signal::Winch => zirbana_service_manager::Signal::Winch,
    }
}

pub(crate) fn refused(failures: NEVec<ServiceError>, prefix: &str, environment: Option<&Name>) -> DeploymentError {
    let translate = |failure: &ServiceError| {
        let ServiceError::Unsupported { service, field, manager, found } = failure else { return None };
        let at = Site::from(Subject::Named { kind: Kind::Daemon, name: service.strip_prefix(prefix)?.parse().ok()? });
        let at = match field {
            zirbana_service_manager::Field::WorkingDirectory => at.key("cwd"),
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

pub(crate) async fn reconcile(manager: &ServiceManager, prefix: &str, services: &[Service], bound: NonZero<usize>) -> Result<(), NEVec<ServiceError>> {
    manager.recover(prefix, bound).await?;
    let observation = manager.observe(prefix, services, bound).await?;
    manager.apply(&manager.plan(prefix, services, &observation)?, bound).await
}

pub(crate) async fn deploy(
    (connection, home): (&zirbana_ssh::Client, &Path),
    root: &Path,
    project: &Project,
    environment: &Name,
    machine: &Id<{ Kind::Machine }>,
    daemons: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>],
    bound: NonZero<usize>,
) -> Result<(), DeploymentError> {
    let (host, prefix) = (Machine::from(connection.clone()), service_prefix(project));
    let wanted = daemons.iter().filter(|daemon| daemon.on == *machine).map(|daemon| Daemon { on: (), ..daemon.clone() }).collect();
    let wanted = located(&host, Manager::Systemd.default_path().as_ref(), wanted, Some(environment), bound).await?;
    let services = wanted.iter().map(|daemon| service(&prefix, daemon, home, root)).collect::<Vec<_>>();
    reconcile(&manager(host, home), &prefix, &services, bound).await.map_err(|failures| refused(failures, &prefix, Some(environment)))
}
