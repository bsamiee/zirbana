use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use validated::Validated;
use zirbana::app::process::{Attempts, Http, Probe, Ready, Restart, Signal, Start, Supervision};
use zirbana::daemon::{Binary, CommandLine, Daemon, Limits, Program, Scope, Supervisor};
use zirbana::environment::Environment;
use zirbana::errors::{By, Field, Refusal, Rule, Subject, grouped};
use zirbana::host::Os;
use zirbana::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind};
use zirbana_machine::Machine;
use zirbana_service_manager::readiness::{Check, Readiness};
use zirbana_service_manager::{Folders, Manager, Service, ServiceError, ServiceId, ServiceManager, readiness};

use super::bootstrap::{destination, engine_path, install_remote};
use crate::DeploymentError;
use crate::host::Host;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

#[must_use]
pub fn service_name(word: &str) -> String { format!("{RESOURCE_PREFIX}{word}") }

#[must_use]
pub fn service_prefix(backend: &Name, environment: &Name) -> String { format!("{RESOURCE_PREFIX}{backend}.{environment}.") }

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
pub fn service(prefix: &str, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, home: &Path) -> Service {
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
        upload: match (program.bare(), binary) {
            (Some(_), Binary::File(source)) => Some(PathBuf::from(source)),
            (_, Binary::File(_) | Binary::Present) => None,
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

pub(crate) fn refusals(failures: NEVec<ServiceError>, prefix: &str, within: &Subject) -> Result<NEVec<Refusal>, NEVec<ServiceError>> {
    let translate = |failure: &ServiceError| {
        let ServiceError::Unsupported { service, field, manager, found } = failure else { return None };
        match field {
            zirbana_service_manager::Field::WorkingDirectory => Some(Refusal::Value { rule: Rule::WorkingDirectory, found: found.clone() }),
            zirbana_service_manager::Field::OpenFiles => Some(Refusal::Unhonored {
                subject: Subject::Thing { kind: Kind::Daemon, name: service.strip_prefix(prefix)?.parse().ok()? }.into(),
                field: Field::Files,
                by: By::Supervisor(match manager {
                    Manager::Launchd => Supervisor::Launchd,
                    Manager::Systemd => Supervisor::Systemd,
                }),
                within: within.clone().into(),
            }),
            _ => None,
        }
    };
    failures.iter().map(translate).collect::<Option<Vec<_>>>().and_then(NEVec::try_from_vec).ok_or(failures)
}

// --- [PROGRAMS]

pub(crate) async fn find_programs<K>(machine: &Machine, folders: &OsStr, daemons: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<BTreeMap<(Scope, String), PathBuf>, NEVec<ServiceError>> {
    let bare = daemons.iter().filter(|daemon| matches!(daemon.binary, Binary::Present)).filter_map(|daemon| Some((daemon.scope, [daemon.command.program.bare()?.to_owned()])));
    let searched = stream::iter(grouped::<_, _, BTreeSet<_>>(bare)).map(async |(scope, names)| {
        let found = machine.find_programs(folders, names, scope_of(scope).into()).await.map_err(ServiceError::from)?;
        Ok::<_, ServiceError>(found.into_iter().map(move |(name, path)| ((scope, name), path)).collect::<Vec<_>>())
    });
    searched.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().ok().map(|found| found.into_iter().flatten().collect())
}

pub fn resolve_programs(
    daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>,
    found: &BTreeMap<(Scope, String), PathBuf>,
    within: &Subject,
) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, NEVec<Refusal>> {
    let (located, refused): (Vec<_>, Vec<_>) = daemons
        .into_iter()
        .map(|daemon| match (daemon.command.program.bare(), &daemon.binary) {
            (Some(program), Binary::Present) => match found.get(&(daemon.scope, program.to_owned())).map(|answered| (answered, answered.to_str().map(str::parse::<Program>))) {
                Some((_, Some(Ok(absolute)))) if absolute.bare().is_none() => Ok(Daemon { command: CommandLine { program: absolute, ..daemon.command }, ..daemon }),
                Some((_, Some(Ok(answer)))) => Err(Refusal::Value { rule: Rule::Program, found: answer.as_ref().to_owned() }),
                Some((_, Some(Err(refused)))) => Err(refused),
                Some((answered, None)) => Err(Refusal::Value { rule: Rule::Program, found: answered.display().to_string() }),
                None => Err(Refusal::Unresolved { subject: (&daemon.id).into(), names: Subject::Program(program.to_owned()), within: Box::new(within.clone()) }),
            },
            (_, _) => Ok(daemon),
        })
        .partition_result();
    NEVec::try_from_vec(refused).map_or(Ok(located), Err)
}

// --- [MACHINES]

pub(crate) fn dependencies(environment: &Name, daemons: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>]) -> Result<(), DeploymentError> {
    let placements = grouped::<_, _, BTreeSet<_>>(daemons.iter().map(|daemon| ((&daemon.on, &daemon.id), [daemon.scope])));
    let duplicates = daemons
        .iter()
        .duplicates_by(|daemon| (daemon.on.name(), daemon.id.name()))
        .map(|daemon| Refusal::Duplicate { subject: Subject::from(&daemon.id), by: NEBTreeSet::new(Subject::from(&daemon.on)) });
    let dependencies = daemons.iter().flat_map(|daemon| {
        daemon.after.iter().filter_map(|after| match placements.get(&(&daemon.on, after)) {
            Some(scopes) if scopes.contains(&daemon.scope) => None,
            Some(_) => Some(Refusal::Unhonored { subject: Subject::from(&daemon.id).into(), field: Field::After, by: By::Supervisor(Supervisor::Systemd), within: Subject::from(&daemon.on).into() }),
            None => Some(Refusal::Unresolved { subject: Subject::from(&daemon.id), names: Subject::from(after), within: Subject::from(&daemon.on).into() }),
        })
    });
    NEVec::try_from_vec(duplicates.chain(dependencies).collect()).map_or(Ok(()), |refusals| Err(DeploymentError::Refused { refusals, environment: Some(environment.clone()) }))
}

pub(crate) async fn reconcile(
    connection: &zirbana_ssh::Client,
    document: &Document,
    environment: &Environment,
    machine: &Id<{ Kind::Machine }>,
    daemons: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>],
    bound: NonZero<usize>,
    controller: &Host,
) -> Result<(), DeploymentError> {
    let environment = environment.id.name();
    let prefix = service_prefix(&document.backend, environment);
    let subject = Subject::from(machine);
    let refused = |refusals| DeploymentError::Refused { refusals, environment: Some(environment.clone()) };
    let wanted = daemons.iter().filter(|daemon| daemon.on == *machine).map(|daemon| Daemon { on: (), ..daemon.clone() }).collect::<Vec<_>>();
    let host = Machine::from(connection.clone());
    let (home, _) = destination(&host, machine.name()).await?;
    let found = find_programs(&host, Os::Linux.default_path().as_ref(), &wanted, bound).await?;
    let wanted = resolve_programs(wanted, &found, &subject).map_err(refused)?;
    let services = wanted.iter().map(|daemon| service(&prefix, daemon, &home)).collect::<Vec<_>>();
    let manager = manager(host.clone(), &home);
    manager.recover(&prefix, bound).await?;
    let observation = manager.observe(&prefix, &services, bound).await?;
    let plan = manager.plan(&prefix, &services, &observation).map_err(|failures| refusals(failures, &prefix, &subject).map_or_else(DeploymentError::from, refused))?;
    let probed = wanted.iter().filter(|daemon| matches!(daemon.keep.ready, Some(Ready::Probe { .. }))).map(|daemon| daemon.scope).collect::<BTreeSet<_>>();
    let failures = stream::iter(probed).filter_map(async |scope| install_remote(&host, machine.name(), controller, scope).await.err()).collect::<Vec<_>>().await;
    NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::observations(errors)))?;
    Ok(manager.apply(&plan, bound).await?)
}
