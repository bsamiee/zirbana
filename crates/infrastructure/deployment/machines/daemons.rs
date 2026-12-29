use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zirbana::app::process::Ready;
use zirbana::daemon::{Binary, CommandLine, Daemon, Program, Supervision};
use zirbana::decoding::read;
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::names::Name;
use zirbana::program::Destination;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::schedule::Schedule;
use zirbana::values::Expression;
use zirbana_docker::Project;
use zirbana_machine::files::{Content, Owner};
use zirbana_machine::{Machine, commands::Privilege};
use zirbana_placement::connection::Access;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::plan::{Difference, Plan, Settings};
use zirbana_service_manager::supervision::{Limits, Logs, Reload, Restart, Scope, ServiceReload, Start, Stop};
use zirbana_service_manager::{Activation, Field, File, Folders, Observation, Readiness, Service, ServiceError, ServiceId, ServiceManager, readiness};

use super::bootstrap::engine_path;
use crate::DeploymentError;
use crate::definition::values::{FileInput, Inputs, Unstarted, Values, plain_variables};
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};

// --- [VALUES] --------------------------------------------------------------------------

const UNIT: &str = "unit";
const VARIABLES: &str = "variables";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Located {
    pub(crate) daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>,
    pub(crate) failures: BTreeMap<Address, DeploymentError>,
}

impl Located {
    pub(crate) fn complete(self) -> Result<Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, DeploymentError> { DeploymentError::all(self.failures.into_values()).map(|()| self.daemons) }
}

// --- [REGISTRATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Activity {
    Running,
    Stopped,
}

impl Activity {
    pub(crate) const fn expected(service: &Service) -> Option<Self> {
        match service.start {
            Activation::Automatic => Some(Self::Running),
            Activation::Stopped => Some(Self::Stopped),
            Activation::OnRequest => None,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Registered {
    pub settings: BTreeMap<String, Vec<String>>,
    pub enabled: bool,
    pub process: Option<Activity>,
    #[serde(skip)]
    pub variables: BTreeMap<String, [u8; 32]>,
}

impl Registered {
    pub(crate) fn read(outputs: Option<&Outputs>) -> Result<Option<Self>, DeploymentError> {
        let stored = outputs.and_then(|outputs| Some((outputs.values.get(UNIT)?, outputs.secrets.get(VARIABLES)?)));
        stored.map(|(unit, variables)| Ok(Self { variables: read(variables.expose_secret().as_bytes())?, ..Self::deserialize(unit)? })).transpose()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SETTINGS]

pub(crate) fn settings_path(project: &Project, duty: &str) -> PathBuf { EngineHome::System.path(Location::Directory(Directory::Store)).join(project.to_string()).join(format!("{duty}.json")) }

pub(crate) async fn write_settings(machine: &Machine, path: &Path, contents: &[u8]) -> Result<String, DeploymentError> {
    machine.place([(path, Content::file(contents, 0o600))], Privilege::Root).await?;
    Ok(settings_revision(contents))
}

pub(crate) fn settings_revision(contents: &[u8]) -> String { hex::encode(Sha256::digest(contents)) }

// --- [NAMES]

pub(crate) fn service_name(word: &str) -> String { format!("{RESOURCE_PREFIX}{word}") }

#[must_use]
pub fn service_prefix(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.") }

pub(crate) fn trust(home: EngineHome<'_>, project: &Project) -> String {
    match home {
        EngineHome::System => format!("{}{project}.", Access::TRUST),
        EngineHome::User(_) => format!("{}/{project}.", home.path(Location::Data).join("ssl").display()),
    }
}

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
    let mut here = daemons.iter().filter(|daemon| daemon.on == *machine).map(|daemon| (Address::from(&daemon.id), daemon)).collect::<BTreeMap<_, _>>();
    let running = here.keys().cloned().collect::<BTreeSet<_>>();
    let mut pending = running.iter().filter(|address| includes(address)).cloned().collect::<BTreeSet<_>>();
    core::iter::from_fn(|| {
        let daemon = here.remove(&pending.pop_first()?)?;
        let after = &daemon.after & &running;
        pending.extend(after.iter().filter(|earlier| here.contains_key(*earlier)).cloned());
        Some(Daemon { on: (), after, ..daemon.clone() })
    })
    .collect()
}

// --- [CONVERSION]

#[must_use]
pub fn service(prefix: &str, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, home: &Path, root: &Path) -> Service {
    let Daemon { id, command: CommandLine { program, arguments }, binary, scope, env, cwd, user, limits, after, logs, keep, schedule, .. } = daemon;
    let Supervision { start, restart, attempts, ready, reload, stop } = keep;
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
                Expression::Literal(value) => Some((key.to_string(), value.to_string())),
                _ => None,
            })
            .collect(),
        working_directory: cwd.as_ref().map(|folder| PathBuf::from(AsRef::<str>::as_ref(folder))),
        user: user.as_ref().map(ToString::to_string),
        limits: Limits { memory: limits.memory.map(|size| size.0), ..*limits },
        logs: logs.map(|logs| Logs { max_size: logs.max_size.0, ..logs }),
        after: after.iter().filter_map(|earlier| earlier.root().try_as_daemon_ref()).map(|name| format!("{prefix}{name}")).collect(),
        start: if schedule.is_some() { Activation::Stopped } else { (*start).into() },
        restart: *restart,
        attempts: *attempts,
        readiness,
        reload: reload.clone().unwrap_or_else(|| ServiceReload::Program(Reload::default())),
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
        let (address, service) = (Address::from(&daemon.id), service(prefix, daemon, home, root));
        match includes(&address).then(|| values.daemon(daemon).settled().resolve(&Unstarted).and_then(|inputs| with_inputs(service.clone(), inputs))) {
            Some(Ok(resolved)) => (resolved, None),
            Some(Err(error)) => (service, Some((address, error))),
            None => (service, None),
        }
    });
    let (services, failures): (Vec<_>, Vec<_>) = declared.unzip();
    (services, failures.into_iter().flatten().collect())
}

fn with_inputs(service: Service, Inputs { variables, files }: Inputs) -> Result<Service, DeploymentError> {
    let files = files.into_iter().map(|FileInput { path, owner, mode, change, content }| {
        let owner = owner.filter(|_| service.id.scope == Scope::System).map(|owner| AsRef::<str>::as_ref(&owner).parse::<Owner>()).transpose()?;
        Ok::<_, DeploymentError>((path.into(), File { bytes: content.expose_secret().into(), mode, owner, on_change: change }))
    });
    Ok(Service { environment: plain_variables(variables), files: files.collect::<Result<_, _>>()?, ..service })
}

pub(crate) fn unresolved<'server, Keep>(
    daemon: &Daemon<Keep, Scope>,
    values: Values<'_>,
    (services, project): (&ServiceManager, &Project),
    suppliers: impl Iterator<Item = &'server Name>,
) -> BTreeSet<Difference> {
    let (program, trust, hosts) = (values.daemon(daemon), trust(EngineHome::new(daemon.scope, &services.home), project), BTreeMap::new());
    let is_connected = program.connections().next().is_some();
    let authorities = suppliers.filter(|_| is_connected).map(|server| Difference::File(Access::Host { hosts: &hosts, trust: &trust }.authority(server).into()));
    let pending = program.pending().filter_map(|destination| match destination {
        Destination::File(path, _) => Some(Difference::File(services.file_path(daemon.scope, Path::new(path)))),
        Destination::Variable(name) => Some(Difference::Variable(name.to_owned())),
        Destination::Setting(..) | Destination::Connection(..) | Destination::Argument(_) | Destination::Mount(..) => None,
    });
    pending.chain(authorities).collect()
}

pub async fn wait_ready(name: &str, Ready { probe, within }: &Ready<NonZero<u16>>) -> Result<(), DeploymentError> {
    let expected = Readiness::Check { check: probe.into(), within: (*within).into(), runner: Vec::new() };
    Ok(readiness::wait(&Machine::Local, Scope::User, name, &expected).await?)
}

pub(crate) fn refused(failures: NEVec<ServiceError>, prefix: &str, environment: Option<&Name>) -> DeploymentError {
    let translate = |failure: &ServiceError| {
        let at = |service: &str| Some(Site::from(Segment::Daemon(service.strip_prefix(prefix)?.parse().ok()?)));
        match failure {
            ServiceError::Unsupported { service, field, manager, found } => {
                let field: &[&str] = match field {
                    Field::WorkingDirectory => &["cwd"],
                    Field::User => &["user"],
                    Field::Environment => &["env"],
                    Field::Files => &["files"],
                    Field::After => &["after"],
                    Field::OpenFiles => &["limits", "files"],
                    _ => return None,
                };
                Some(at(service)?.keys(field).refuse(format!("{manager} cannot honor `{found}`")))
            }
            ServiceError::ForeignFile { service, path } | ServiceError::ContestedFile { path, services: [service, _] } =>
                Some(at(&service.name)?.keys(&["files", path.to_str()?]).refuse(failure.to_string())),
            _ => None,
        }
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
    let (daemons, refusals) = resolve_programs(daemons, &found);
    let failures = refusals.into_iter().map(|(owner, refusal)| (owner, DeploymentError::Refused { refusals: NEVec::new(refusal), environment: environment.cloned() }));
    Ok(Located { daemons, failures: failures.collect() })
}

#[must_use]
pub fn resolve_programs(
    daemons: Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>,
    found: &BTreeMap<Scope, BTreeMap<String, PathBuf>>,
) -> (Vec<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, BTreeMap<Address, Refusal>) {
    let resolved = daemons.into_iter().map(|daemon| {
        let owner = Address::from(&daemon.id);
        let (daemon, refusal) = resolve(daemon, |scope, program| found.get(&scope)?.get(program).map(PathBuf::as_path));
        (daemon, refusal.map(|refusal| (owner, refusal)))
    });
    let (daemons, refusals): (_, Vec<_>) = resolved.unzip();
    (daemons, refusals.into_iter().flatten().collect())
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
    let scheduled =
        schedule.map(|(schedule, timeout)| crate::application::workloads::Registration::daemon(manager, machine.cloned(), schedule, timeout, service).and_then(|held| held.outputs(previous)));
    let Settings { fields, variables } = manager.settings(service)?;
    let registered = Registered { settings: fields, enabled: service.start == Activation::Automatic, process: Activity::expected(service), variables };
    let outputs = scheduled.transpose()?.unwrap_or_default().with(UNIT, &registered)?;
    Ok(outputs.with_secret(VARIABLES, serde_json::to_string(&registered.variables)?.into()))
}

pub(crate) async fn supervise_bound(
    manager: &ServiceManager,
    prefix: &str,
    environment: Option<&Name>,
    services: Vec<Service>,
    (name, schedule, previous, machine): (&Name, Option<(Schedule, Option<Duration>)>, Option<&Outputs>, Option<&Name>),
    inputs: Inputs,
    bound: NonZero<usize>,
) -> Result<Outputs, DeploymentError> {
    let unit = format!("{prefix}{name}");
    let (own, others): (Vec<_>, Vec<_>) = services.into_iter().partition(|service| service.id.name == unit);
    let service = own.into_iter().next().ok_or_else(|| DeploymentError::Destination { name: unit, reason: "is no longer declared".to_owned() })?;
    let service = with_inputs(service, inputs)?;
    let registered = outputs(manager, &service, machine, schedule, previous)?;
    let services = others.into_iter().chain([service]).collect::<Vec<_>>();
    supervise(manager, prefix, environment, &services, &|daemon| daemon.name() == name, bound).await?;
    Ok(registered)
}
