use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use zirbana::app::process::{Liveness, Ready};
use zirbana::daemon::{Binary, CommandLine, Daemon, HostDuty, Program, Supervision};
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::names::Name;
use zirbana::program::Destination;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana::values::Expression;
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_machine::files::Owner;
use zirbana_placement::connection::{CONTAINER_AUTHORITIES, authority, shared_authority};
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::plan::{Difference, Plan, Settings};
use zirbana_service_manager::supervision::{Limits, Logs, Reload, Restart, Scope, ServiceReload, Start, Stop};
use zirbana_service_manager::{Activation, Field, File, Folders, Observation, Readiness, Service, ServiceError, ServiceId, ServiceManager, Trigger, readiness};

use super::bootstrap::engine_path;
use crate::definition::values::{FileInput, Inputs, Unstarted, Values, authority_path, plain_variables};
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX};
use crate::state::work::duties::Duty;
use crate::state::work::machines::{self, Activity, Unit, UnitSecrets};
use crate::state::work::registration::Registration;
use crate::state::work::{Infrastructure, Resource};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Located<Keep> {
    pub(crate) daemons: Vec<Daemon<Keep, Scope>>,
    pub(crate) failures: BTreeMap<Address, DeploymentError>,
}

impl<Keep> Located<Keep> {
    pub(crate) fn complete(self) -> Result<Vec<Daemon<Keep, Scope>>, DeploymentError> { DeploymentError::all(self.failures.into_values()).map(|()| self.daemons) }
}

// --- [SERVICES]

pub(crate) struct ProjectServices<'run> {
    pub(crate) manager: ServiceManager,
    pub(crate) prefix: String,
    project: &'run Project,
    environment: Option<&'run Name>,
    machine: Option<&'run Id<{ Kind::Machine }>>,
    bound: NonZero<usize>,
}

impl<'run> ProjectServices<'run> {
    pub(crate) fn new(manager: ServiceManager, project: &'run Project, environment: Option<&'run Name>, machine: Option<&'run Id<{ Kind::Machine }>>, bound: NonZero<usize>) -> Self {
        Self { manager, prefix: service_prefix(project), project, environment, machine, bound }
    }

    pub(crate) fn daemon_id(&self, service: &str) -> Option<Id<{ Kind::Daemon }>> { Id::parse_name(service.strip_prefix(&self.prefix)?).ok() }

    // --- [DECLARATIONS]

    pub(crate) fn configured(
        &self,
        daemons: &[Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>],
        root: &Path,
        values: Values<'_>,
        includes: impl Fn(&Address) -> bool,
    ) -> (Vec<Service>, Vec<(Address, DeploymentError)>) {
        let declared = daemons.iter().map(|daemon| {
            let (address, service) = (Address::from(&daemon.id), service(&self.prefix, daemon, &self.manager.home, root));
            let filled = includes(&address).then(|| values.daemon(daemon).settled().resolve(&Unstarted).and_then(|inputs| with_inputs(service.clone(), inputs)));
            match filled.transpose() {
                Ok(filled) => (filled.unwrap_or(service), None),
                Err(error) => (service, Some((address, error))),
            }
        });
        let (services, failures): (Vec<_>, Vec<_>) = declared.unzip();
        (services, failures.into_iter().flatten().collect())
    }

    pub(crate) fn unresolved<'server, Keep>(&self, daemon: &Daemon<Keep, Scope>, values: Values<'_>, suppliers: impl Iterator<Item = &'server Name>) -> BTreeSet<Difference> {
        let (program, trust) = (values.daemon(daemon), trust(EngineHome::new(daemon.scope, &self.manager.home), self.project));
        let is_connected = program.connections().next().is_some();
        let authorities = suppliers.map(|server| authority(&trust, server)).chain([shared_authority(&trust)]).filter(|_| is_connected).map(|file| Difference::File(file.into()));
        let pending = program.pending().filter_map(|destination| match destination {
            Destination::File(path, _) => Some(Difference::File(self.manager.file_path(daemon.scope, Path::new(path)))),
            Destination::Variable(name) => Some(Difference::Variable(name.to_owned())),
            Destination::Setting(..) | Destination::Connection(..) | Destination::Argument(_) | Destination::Mount(..) => None,
        });
        let stated = program.authorities().map(|held| Difference::File(authority_path(&trust, held.app, held.key).into()));
        pending.chain(authorities).chain(stated).collect()
    }

    // --- [CHANGES]

    pub(crate) async fn observe(&self, services: &[Service]) -> Result<Observation, DeploymentError> { self.manager.observe(&self.prefix, services).await.map_err(|failures| self.refused(failures)) }

    pub(crate) fn planned(&self, services: &[Service], observed: &Observation) -> Result<Plan, DeploymentError> {
        Plan::new(&self.manager, &self.prefix, services, observed).map_err(|failures| self.refused(failures))
    }

    pub(crate) async fn plan(&self, services: &[Service]) -> Result<Plan, DeploymentError> { self.planned(services, &self.observe(services).await?) }

    pub(crate) async fn reconcile(&self, services: &[Service], includes: &dyn Fn(&Id<{ Kind::Daemon }>) -> bool, observed: Option<&Observation>) -> Result<(), DeploymentError> {
        let is_selected = |service: &ServiceId| self.daemon_id(&service.name).is_some_and(|daemon| includes(&daemon));
        let is_current = |plan: Plan| !plan.changes().map(|change| &change.service).chain(plan.interrupted()).any(is_selected);
        if observed.and_then(|observed| self.planned(services, observed).ok()).is_some_and(is_current) {
            return Ok(());
        }
        self.manager.reconcile(&self.prefix, services, is_selected, self.bound).await.map_err(|failures| self.refused(failures))
    }

    pub(crate) async fn bind<Keep, On>(
        &self,
        services: Vec<Service>,
        daemon: &Daemon<Keep, Scope, On>,
        inputs: Inputs,
        previous: Option<&UnitSecrets>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let name = format!("{}{}", self.prefix, daemon.id.name());
        let (own, others): (Vec<_>, Vec<_>) = services.into_iter().partition(|service| service.id.name == name);
        let service = own.into_iter().next().ok_or_else(|| DeploymentError::Destination { name, reason: "is no longer declared".to_owned() })?;
        let service = with_inputs(service, inputs)?;
        let outputs = self.daemon(&service, daemon, previous)?;
        self.reconcile(&others.into_iter().chain([service]).collect::<Vec<_>>(), &|id| *id == daemon.id, None).await?;
        Ok(outputs)
    }

    // --- [RECORDS]

    pub(crate) fn daemon<Keep, On>(&self, service: &Service, daemon: &Daemon<Keep, Scope, On>, previous: Option<&UnitSecrets>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let registration = daemon.schedule.clone().map(|schedule| {
            let target = self.machine.cloned().map(ComputeTarget::Machine);
            let registration = Registration::daemon(&self.manager, target, schedule, daemon.timeout, service)?;
            let registered = registration.registered;
            Ok::<_, DeploymentError>(registration.activated(previous.and_then(|unit| unit.registration.as_ref()), registered))
        });
        self.registered::<machines::Daemon>(service, registration.transpose()?)
    }

    pub(crate) fn duty(&self, service: &Service) -> Result<Outputs<Infrastructure>, DeploymentError> { self.registered::<Duty>(service, None) }

    fn registered<K: Resource<Outputs = Unit, Secrets = UnitSecrets>>(&self, service: &Service, registration: Option<Registration>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Settings { fields, variables } = self.manager.settings(service)?;
        let unit = Unit { settings: fields, enabled: service.start == Activation::Automatic, process: Activity::expected(service) };
        Ok(K::complete(unit, UnitSecrets { variables, registration }))
    }

    // --- [REFUSALS]

    fn refused(&self, failures: NEVec<ServiceError>) -> DeploymentError {
        let translate = |failure: &ServiceError| match failure {
            ServiceError::Unsupported { service, field, manager, value } => {
                let field: &[&str] = match field {
                    Field::WorkingDirectory => &["cwd"],
                    Field::User => &["user"],
                    Field::Environment => &["env"],
                    Field::Files => &["files"],
                    Field::After => &["after"],
                    Field::OpenFiles => &["limits", "files"],
                    _ => return None,
                };
                Some(Site::from(&self.daemon_id(service)?).keys(field).refuse(format!("{manager} cannot honor `{value}`")))
            }
            ServiceError::ForeignFile { service, path } | ServiceError::ContestedFile { path, services: [service, _] } =>
                Some(Site::from(&self.daemon_id(&service.name)?).keys(&["files", path.to_str()?]).refuse(failure.to_string())),
            _ => None,
        };
        let refusals = failures.iter().map(translate).collect::<Option<Vec<_>>>().and_then(NEVec::try_from_vec);
        refusals.map_or_else(|| failures.into(), |refusals| DeploymentError::Refused { refusals, environment: self.environment.cloned() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [UNITS]

pub(crate) fn lasting(unit: Service) -> Service {
    let environment = [("ZIRBANA_LOG", "warn")].map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    Service { trigger: Trigger::Continuous { restart: Restart::Always, .. }, environment, ..unit }
}

pub(crate) async fn keep_unit(service: Service, machine: Machine, home: &Path) -> Result<(), DeploymentError> {
    let prefix = service.id.name.clone();
    Ok(manager(machine, home).reconcile(&prefix, &[service], |_| true, NonZero::<usize>::MIN).await?)
}

pub(crate) async fn end_unit(id: &ServiceId, machine: Machine) -> Result<(), DeploymentError> {
    let home = machine.home().await?;
    Ok(manager(machine, &home).reconcile(&id.name, &[], |_| true, NonZero::<usize>::MIN).await?)
}

// --- [NAMES]

pub(crate) fn settings_path(project: &Project, unit: &str) -> PathBuf { EngineHome::System.path(Location::Directory(Directory::Store)).join(project.to_string()).join(format!("{unit}.json")) }

pub(crate) fn unit_place(project: &Project, duty: HostDuty) -> (ServiceId, PathBuf) {
    (ServiceId::new(format!("{}{duty}", service_prefix(project)), Scope::System), settings_path(project, duty.into_str()))
}

pub(crate) fn service_name(word: &str) -> String { format!("{RESOURCE_PREFIX}{word}") }

#[must_use]
pub fn service_prefix(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.") }

pub(crate) fn trust(home: EngineHome<'_>, project: &Project) -> String {
    match home {
        EngineHome::System => format!("{CONTAINER_AUTHORITIES}{project}."),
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

impl EngineHome<'_> {
    pub(crate) fn services(self) -> ServiceManager {
        match self {
            Self::User(folder) => manager(Machine::LOCAL, folder),
            Self::System => manager(Machine::LOCAL, Path::new("/")),
        }
    }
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

impl Activity {
    pub(crate) const fn expected(service: &Service) -> Option<Self> {
        match service.start {
            Activation::Automatic => Some(Self::Running),
            Activation::Stopped => Some(Self::Stopped),
            Activation::OnRequest => None,
        }
    }
}

#[must_use]
pub fn service(prefix: &str, daemon: &Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>, home: &Path, root: &Path) -> Service {
    let Daemon { id, command: CommandLine { program, arguments }, binary, scope, env, cwd, user, limits, after, logs, keep, schedule, .. } = daemon;
    let Supervision { start, restart, attempts, ready, live, reload, stop } = keep;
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
        trigger: Trigger::Continuous {
            restart: *restart,
            attempts: *attempts,
            readiness,
            watchdog: live.as_ref().and_then(|live| if let Liveness::Notify(silence) = live { Some((*silence).into()) } else { None }),
            reload: reload.clone().unwrap_or_else(|| ServiceReload::Program(Reload::default())),
            ..
        },
        stop: Stop { within: stop.within.into(), ..*stop },
        ..
    }
}

fn with_inputs(service: Service, Inputs { variables, files, .. }: Inputs) -> Result<Service, DeploymentError> {
    let files = files.into_iter().map(|FileInput { path, owner, mode, change, content }| {
        let owner = owner.filter(|_| service.id.scope == Scope::System).map(|owner| AsRef::<str>::as_ref(&owner).parse::<Owner>()).transpose()?;
        Ok::<_, DeploymentError>((path.into(), File { bytes: content.expose_secret().into(), mode, owner, on_change: change }))
    });
    Ok(Service { environment: plain_variables(variables), files: files.collect::<Result<_, _>>()?, ..service })
}

pub async fn wait_ready(name: &str, Ready { probe, within }: &Ready<NonZero<u16>>) -> Result<(), DeploymentError> {
    let expected = Readiness::Check { check: probe.into(), within: (*within).into(), runner: Vec::new() };
    Ok(readiness::wait(&Machine::LOCAL, Scope::User, name, &expected).await?)
}

// --- [PROGRAMS]

pub(crate) async fn located<Keep>(machine: &Machine, folders: &OsStr, daemons: Vec<Daemon<Keep, Scope>>, bound: NonZero<usize>) -> Result<Located<Keep>, DeploymentError> {
    let bare = daemons.iter().filter(|daemon| matches!(daemon.binary, Binary::Present)).filter_map(|daemon| Some((daemon.scope, [daemon.command.program.bare()?])));
    let searched = stream::iter(grouped::<_, _, BTreeSet<&str>>(bare)).map(async |(scope, names)| {
        let found = machine.with_privilege(scope.into()).find_programs(folders, names).await.map_err(ServiceError::from)?;
        Ok::<_, DeploymentError>((scope, found))
    });
    let (found, failed): (BTreeMap<_, _>, Vec<_>) = searched.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    DeploymentError::all(failed)?;
    let (daemons, refusals) = resolve_programs(daemons, &found);
    let failures = refusals.into_iter().map(|(owner, missing)| (owner, DeploymentError::foreign(FailureClass::Unavailable, missing)));
    Ok(Located { daemons, failures: failures.collect() })
}

#[must_use]
pub fn resolve_programs<Keep>(daemons: Vec<Daemon<Keep, Scope>>, found: &BTreeMap<Scope, BTreeMap<String, PathBuf>>) -> (Vec<Daemon<Keep, Scope>>, BTreeMap<Address, Refusal>) {
    let resolved = daemons.into_iter().map(|daemon| match absolute(&daemon, found) {
        Ok(program) => (Daemon { command: CommandLine { program, ..daemon.command }, ..daemon }, None),
        Err(reason) => {
            let refusal = (Address::from(&daemon.id), Site::from(&daemon.id).key("command").index(0).refuse(reason));
            (daemon, Some(refusal))
        }
    });
    let (daemons, refusals): (_, Vec<_>) = resolved.unzip();
    (daemons, refusals.into_iter().flatten().collect())
}

fn absolute<Keep>(Daemon { command: CommandLine { program, .. }, binary, scope, .. }: &Daemon<Keep, Scope>, found: &BTreeMap<Scope, BTreeMap<String, PathBuf>>) -> Result<Program, String> {
    let Some(bare) = program.bare().filter(|_| matches!(binary, Binary::Present)) else { return Ok(program.clone()) };
    let path = found.get(scope).and_then(|programs| programs.get(bare)).ok_or_else(|| format!("no `{bare}` is on the search path of its host"))?;
    let path = path.to_str().ok_or_else(|| format!("`{}` is not UTF-8 text", path.display()))?;
    let program = path.parse::<Program>().map_err(|invalid| invalid.to_string())?;
    Some(program).filter(|program| program.bare().is_none()).ok_or_else(|| format!("`{path}` is no path from `/`"))
}
