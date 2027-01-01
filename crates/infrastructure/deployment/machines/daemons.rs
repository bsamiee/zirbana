use core::fmt::Display;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use serde::de::DeserializeOwned;
use zirbana::app::process::{Lifecycle, Probe};
use zirbana::daemon::{CommandLine, Daemon, HostDuty, MEMBER, Notify, Program, ROUTER};
use zirbana::decoding::read;
use zirbana::errors::{Site, grouped};
use zirbana::names::Name;
use zirbana::program::Destination;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::values::Expression;
use zirbana_docker::Project;
use zirbana_machine::Machine;
use zirbana_machine::files::Owner;
use zirbana_placement::connection::{CONTAINER_AUTHORITIES, authority, shared_authority};
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::plan::{Difference, Plan, Settings};
use zirbana_service_manager::supervision::{Check, Field, Limits, Logs, Manager, Restart, Scope, ServiceReload, Start, Stop};
use zirbana_service_manager::{File, Folders, Observation, Readiness, Service, ServiceError, ServiceGroup, ServiceId, ServiceManager, Trigger};

use super::bootstrap::engine_path;
use crate::definition::values::{FileInput, Inputs, Unstarted, authority_path, plain_variables};
use crate::host;
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::duties::Duty;
use crate::state::work::machines::{self, Activity, Unit, UnitSecrets};
use crate::state::work::registration::Registration;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Programs {
    pub(crate) daemons: Vec<Daemon<Scope>>,
    pub(crate) services: Vec<Service>,
    pub(crate) failures: BTreeMap<Address, DeploymentError>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, derive_more::From)]
pub(crate) enum UnitName {
    #[from]
    Duty(HostDuty),
    #[display("{}", _0.name())]
    Daemon(Id<{ Kind::Daemon }>),
    #[display("{_0}.{MEMBER}")]
    Member(String),
    #[display("{_0}.{ROUTER}")]
    Router(String),
}

impl UnitName {
    pub(crate) fn read(project: &Project, service: &str) -> Option<Self> {
        let unit = service.strip_prefix(&service_prefix(project))?;
        match unit.rsplit_once('.') {
            Some((instance, MEMBER)) => Some(Self::Member(instance.to_owned())),
            Some((instance, ROUTER)) => Some(Self::Router(instance.to_owned())),
            Some(_) => None,
            None => unit.parse().map(Self::Duty).ok().or_else(|| Id::parse_name(unit).map(Self::Daemon).ok()),
        }
    }

    pub(crate) fn owner(&self, machine: Option<&Id<{ Kind::Machine }>>) -> Option<Address> {
        match self {
            Self::Duty(duty) => Some(machine.map_or_else(|| Segment::from(*duty).into(), |machine| Address::from(machine).child((*duty).into()))),
            Self::Daemon(id) => Some(id.into()),
            Self::Member(_) | Self::Router(_) => None,
        }
    }

    pub(crate) fn service_name(&self, project: &Project) -> String { format!("{}{self}", service_prefix(project)) }
    pub(crate) fn id(&self, project: &Project, scope: Scope) -> ServiceId { ServiceId::new(self.service_name(project), scope) }
    pub(crate) fn place(&self, project: &Project) -> (ServiceId, PathBuf) { (self.id(project, Scope::System), settings_path(project, self)) }

    pub(crate) fn continuous(&self, duty: &impl host::duty::Duty, project: &Project, version: &str) -> Result<Service, DeploymentError> {
        let unit = duty.unit(self.place(project), &EngineHome::System.path(Location::Engine { version }))?;
        Ok(Service { trigger: Trigger::Continuous { restart: Restart::Always, .. }, ..unit })
    }

    pub(crate) async fn settings<T: DeserializeOwned>(&self, machine: &Machine, project: &Project) -> Result<Option<T>, DeploymentError> {
        let installed = machine.root().read(&settings_path(project, self)).await?;
        Ok(installed.map(|installed| read(&installed)).transpose()?)
    }

    pub(crate) async fn dismiss(&self, machine: Machine, project: &Project) -> Result<(), DeploymentError> { Ok(services_on(machine).await?.uninstall(&self.service_name(project)).await?) }
}

pub(crate) struct ProjectServices<'run> {
    pub(crate) manager: ServiceManager,
    pub(crate) prefix: String,
    context: &'run Context<'run>,
    machine: Option<&'run Id<{ Kind::Machine }>>,
}

impl<'run> ProjectServices<'run> {
    pub(crate) fn new(context: &'run Context<'run>, manager: ServiceManager, machine: Option<&'run Id<{ Kind::Machine }>>) -> Self {
        Self { manager, prefix: service_prefix(&context.project), context, machine }
    }

    pub(crate) fn unit(&self, service: &str) -> Option<UnitName> { UnitName::read(&self.context.project, service) }
    pub(crate) fn owner(&self, service: &str) -> Option<Address> { self.unit(service)?.owner(self.machine) }

    // --- [DECLARATIONS]

    pub(crate) async fn programs(&self, daemons: &[Daemon<Scope, Id<{ Kind::Machine }>>], includes: impl Fn(&Address) -> bool) -> Programs {
        let here = self.machine.map_or_default(|machine| related(daemons, machine, &includes));
        let (daemons, mut failures) = located(&self.manager.machine, Manager::Systemd.default_path().as_ref(), here).await;
        let (services, unfilled) = self.configured(&daemons, |owner| includes(owner) && !failures.contains_key(owner));
        failures.extend(unfilled);
        Programs { daemons, services, failures }
    }

    pub(crate) fn configured(&self, daemons: &[Daemon<Scope>], includes: impl Fn(&Address) -> bool) -> (Vec<Service>, Vec<(Address, DeploymentError)>) {
        let declared = daemons.iter().map(|daemon| {
            let (address, service) = (Address::from(&daemon.id), service(&self.prefix, daemon, &self.manager.home, &self.context.host.root));
            let filled = includes(&address).then(|| self.context.values().daemon(daemon).settled().resolve(&Unstarted).and_then(|inputs| with_inputs(service.clone(), inputs)));
            match filled.transpose() {
                Ok(filled) => (filled.unwrap_or(service), None),
                Err(error) => (service, Some((address, error))),
            }
        });
        let (services, failures): (Vec<_>, Vec<_>) = declared.unzip();
        (services, failures.into_iter().flatten().collect())
    }

    pub(crate) fn unresolved<'server>(&self, daemon: &Daemon<Scope>, suppliers: impl Iterator<Item = &'server Name>) -> BTreeSet<Difference> {
        let (values, trust) = (self.context.values(), trust(EngineHome::new(daemon.scope, &self.manager.home), &self.context.project));
        let program = values.daemon(daemon);
        let is_connected = program.connections().next().is_some();
        let authorities = suppliers.map(|server| authority(&trust, server)).chain([shared_authority(&trust)]).filter(|_| is_connected).map(|file| Difference::File(file.into()));
        let pending = program.pending().filter_map(|destination| match destination {
            Destination::File(path, _) => Some(Difference::File(self.manager.file_path(daemon.scope, Path::new(path)))),
            Destination::Variable(name) => Some(Difference::Variable(name.to_owned())),
            Destination::Setting(..) | Destination::Connection(..) | Destination::Argument(_) | Destination::Mount(..) => None,
        });
        let stated = program.authorities().map(|held| Difference::File(authority_path(&trust, held.connection).into()));
        pending.chain(authorities).chain(stated).collect()
    }

    // --- [CHANGES]

    pub(crate) async fn observe(&self, services: &[Service]) -> Result<Observation, DeploymentError> { self.manager.observe(&self.prefix, services).await.map_err(|failures| self.refused(failures)) }

    pub(crate) fn planned(&self, services: &[Service], observed: &Observation) -> Result<Plan, DeploymentError> {
        Plan::new(&self.manager.group(&self.prefix), services, observed).map_err(|failures| self.refused(failures))
    }

    pub(crate) async fn plan(&self, services: &[Service]) -> Result<Plan, DeploymentError> { self.planned(services, &self.observe(services).await?) }

    pub(crate) async fn reconcile(&self, services: &[Service], includes: &dyn Fn(&UnitName) -> bool, observed: Option<&Observation>) -> Result<(), DeploymentError> {
        let is_selected = |service: &ServiceId| self.unit(&service.name).is_some_and(|unit| includes(&unit));
        let group = ServiceGroup { is_selected: &is_selected, bound: self.context.run.parallel, ..self.manager.group(&self.prefix) };
        if observed.is_some_and(|observed| Plan::new(&group, services, observed).is_ok_and(|plan| plan.is_empty())) {
            return Ok(());
        }
        group.reconcile(services).await.map_err(|failures| self.refused(failures))
    }

    pub(crate) async fn bind<On>(&self, services: Vec<Service>, daemon: &Daemon<Scope, On>, inputs: Inputs, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let unit = UnitName::Daemon(daemon.id.clone());
        let name = unit.service_name(&self.context.project);
        let (own, others): (Vec<_>, Vec<_>) = services.into_iter().partition(|service| service.id.name == name);
        let service = own.into_iter().next().ok_or_else(|| DeploymentError::refused(name, "is no longer declared"))?;
        let service = with_inputs(service, inputs)?;
        let outputs = self.daemon(&service, daemon, state)?;
        self.reconcile(&others.into_iter().chain([service]).collect::<Vec<_>>(), &|selected| *selected == unit, None).await?;
        Ok(outputs)
    }

    fn refused(&self, failures: NEVec<ServiceError>) -> DeploymentError {
        let declared = |service: &str| if let UnitName::Daemon(daemon) = self.unit(service)? { Some(Site::from(&daemon)) } else { None };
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
                Some(declared(service)?.keys(field).refuse(format!("{manager} cannot honor `{value}`")))
            }
            ServiceError::ForeignFile { service, path } | ServiceError::ContestedFile { path, services: [service, _] } =>
                Some(declared(&service.name)?.keys(&["files", path.to_str()?]).refuse(failure.to_string())),
            _ => None,
        };
        let refusals = failures.iter().map(translate).collect::<Option<Vec<_>>>().and_then(NEVec::try_from_vec);
        refusals.map_or_else(|| failures.into(), |refusals| DeploymentError::from(refusals).within(Some(self.context.environment.id.name())))
    }

    // --- [RECORDS]

    pub(crate) fn daemon<On>(&self, service: &Service, daemon: &Daemon<Scope, On>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let registration = daemon.schedule.clone().map(|schedule| {
            let target = self.machine.cloned().map(ComputeTarget::Machine);
            let registration = Registration::daemon(&self.manager, target, schedule, daemon.timeout, service)?;
            let previous = state.secrets::<machines::Daemon>(&Address::from(&daemon.id)).and_then(|unit| unit.registration.as_ref());
            Ok::<_, DeploymentError>(registration.continued(previous))
        });
        let (unit, secrets) = Unit::of(service, self.manager.settings(service)?, registration.transpose()?);
        Ok(Outputs::confidential::<machines::Daemon>(unit, secrets))
    }

    pub(crate) fn duty(&self, service: &Service) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (unit, secrets) = Unit::of(service, self.manager.settings(service)?, None);
        Ok(Outputs::confidential::<Duty>(unit, secrets))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

pub fn service_prefix(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.") }

pub(crate) fn settings_path(project: &Project, unit: impl Display) -> PathBuf { EngineHome::System.path(Location::Store).join(project.to_string()).join(format!("{unit}.json")) }
pub(crate) fn service_name(word: &str) -> String { format!("{RESOURCE_PREFIX}{word}") }

pub(crate) fn trust(home: EngineHome<'_>, project: &Project) -> String {
    match home {
        EngineHome::System => format!("{CONTAINER_AUTHORITIES}{project}."),
        EngineHome::User(_) => format!("{}/{project}.", home.path(Location::Data).join("ssl").display()),
    }
}

// --- [MANAGERS]

pub fn manager(machine: Machine, home: &Path) -> ServiceManager {
    let folders = |engine_home: EngineHome<'_>| {
        let [working, state, programs, logs] = [Location::Data, Location::Daemons, Location::Programs, Location::Logs].map(|folder| engine_home.path(folder));
        Folders { working, state, programs, logs }
    };
    ServiceManager::new(machine, home.to_owned(), folders(EngineHome::User(home)), folders(EngineHome::System))
}

pub(crate) async fn services_on(machine: Machine) -> Result<ServiceManager, DeploymentError> {
    let home = machine.home().await?;
    Ok(manager(machine, &home))
}

impl EngineHome<'_> {
    pub(crate) fn services(self) -> ServiceManager {
        match self {
            Self::User(folder) => manager(Machine::LOCAL, folder),
            Self::System => manager(Machine::LOCAL, Path::new("/")),
        }
    }
}

// --- [CONVERSION]

pub fn service(prefix: &str, daemon: &Daemon<Scope>, home: &Path, root: &Path) -> Service {
    let Daemon { id, command: CommandLine { program, arguments }, binary, scope, env, cwd, user, limits, after, logs, start, attempts, notify, watchdog, keep, schedule, .. } = daemon;
    let Lifecycle { ready, start_timeout, reload, stop, .. } = keep;
    let name = format!("{prefix}{}", id.name());
    let within = (*start_timeout).into();
    let probed = ready.as_ref().map(|probe| {
        let engine = engine_path(EngineHome::new(*scope, home)).display().to_string();
        let runner = [engine, "internal".to_owned(), "ready".to_owned(), name.clone(), serde_json::to_string(probe).unwrap_or_default(), start_timeout.to_string()];
        Readiness::Check { check: own_check(probe), within, runner: runner.into() }
    });
    Service {
        id: ServiceId::new(name, *scope),
        program: program.as_ref().to_owned(),
        arguments: arguments.clone(),
        upload: binary.as_ref().map(|source| root.join(source)),
        environment: env
            .iter()
            .filter_map(|(key, value)| match value {
                Expression::Literal(value) => Some((key.to_string(), value.to_string())),
                Expression::Derived(_) => None,
            })
            .collect(),
        working_directory: cwd.as_ref().map(|folder| PathBuf::from(AsRef::<str>::as_ref(folder))),
        user: user.as_ref().map(ToString::to_string),
        limits: Limits { memory: limits.memory.map(|size| size.0), ..*limits },
        logs: logs.map(|logs| Logs { max_size: logs.max_size.0, ..logs }),
        after: after.iter().filter_map(|earlier| earlier.root().try_as_daemon_ref()).map(|name| format!("{prefix}{name}")).collect(),
        start: schedule.is_none().then_some(*start),
        trigger: Trigger::Continuous {
            restart: daemon.restart(),
            attempts: *attempts,
            readiness: notify.map(|_| Readiness::Notify { within }).or(probed),
            watchdog: watchdog.map(Into::into),
            reload: match notify {
                Some(Notify::Reload) => ServiceReload::Notify,
                Some(Notify::Ready) | None => ServiceReload::Program(reload.clone().unwrap_or_default()),
            },
            ..
        },
        stop: Stop { within: stop.within.into(), ..*stop },
        ..
    }
}

pub async fn wait_ready(name: &str, probe: &Probe, within: Duration) -> Result<(), DeploymentError> {
    let check = probe.check(None).map_err(|unknown| DeploymentError::refused(name, unknown))?;
    let expected = Readiness::Check { check, within, .. };
    Ok(expected.wait(&Machine::LOCAL, &ServiceId::new(name.to_owned(), Scope::User)).await?)
}

impl Unit {
    pub(crate) fn of(service: &Service, Settings { fields, variables }: Settings, registration: Option<Registration>) -> (Self, UnitSecrets) {
        let unit = Self { settings: fields, enabled: service.start == Some(Start::Automatic), process: Activity::expected(service) };
        (unit, UnitSecrets { variables, registration })
    }
}

impl Activity {
    pub(crate) const fn expected(service: &Service) -> Option<Self> {
        match service.start {
            Some(Start::Automatic) => Some(Self::Running),
            None => Some(Self::Stopped),
            Some(Start::Manual) => None,
        }
    }
}

#[expect(clippy::expect_used, reason = "A definition whose daemon has a probe without a port of its own does not compile")]
pub(crate) fn own_check(probe: &Probe) -> Check { probe.check(None).expect("the port that a daemon's probe states") }

fn with_inputs(service: Service, Inputs { variables, files, .. }: Inputs) -> Result<Service, DeploymentError> {
    let files = files.into_iter().map(|FileInput { path, owner, mode, change, content }| {
        let owner = owner.filter(|_| service.id.scope == Scope::System).map(|owner| AsRef::<str>::as_ref(&owner).parse::<Owner>()).transpose()?;
        Ok::<_, DeploymentError>((path.into(), File { bytes: content.expose_secret().into(), mode, owner, on_change: change }))
    });
    Ok(Service { environment: plain_variables(variables), files: files.collect::<Result<_, _>>()?, ..service })
}

// --- [PROGRAMS]

pub(crate) async fn located(machine: &Machine, folders: &OsStr, daemons: Vec<Daemon<Scope>>) -> (Vec<Daemon<Scope>>, BTreeMap<Address, DeploymentError>) {
    let bare = |daemon: &Daemon<Scope>| daemon.command.program.bare().filter(|_| daemon.binary.is_none()).map(str::to_owned);
    let sought = grouped::<_, _, BTreeSet<_>>(daemons.iter().filter_map(|daemon| Some((daemon.scope, [bare(daemon)?]))));
    let searching = sought.into_iter().map(async |(scope, names)| {
        let found = machine.with_privilege(scope.into()).find_programs(folders, names).await;
        (scope, found.map_err(|error| DeploymentError::from(ServiceError::from(error))))
    });
    let found = join_all(searching).await.into_iter().collect::<BTreeMap<_, _>>();
    let missing = |daemon: &Daemon<Scope>, reason: String| DeploymentError::reported(FailureClass::Unavailable, Site::from(&daemon.id).key("command").index(0).refuse(reason));
    let program = |daemon: &Daemon<Scope>| {
        let Some(name) = bare(daemon) else { return Ok(daemon.command.program.clone()) };
        let programs = found.get(&daemon.scope).map(Result::as_ref).transpose().map_err(|unread| unread.clone().at(&daemon.id))?;
        let path = programs.and_then(|programs| programs.get(&name)).ok_or_else(|| missing(daemon, format!("no `{name}` is on the search path of its host")))?;
        path.display().to_string().parse::<Program>().map_err(|invalid| missing(daemon, invalid.to_string()))
    };
    let resolved = daemons.into_iter().map(|daemon| match program(&daemon) {
        Ok(program) => (Daemon { command: CommandLine { program, ..daemon.command }, ..daemon }, None),
        Err(failure) => {
            let owner = Address::from(&daemon.id);
            (daemon, Some((owner, failure)))
        }
    });
    let (daemons, failures): (_, Vec<_>) = resolved.unzip();
    (daemons, failures.into_iter().flatten().collect())
}

fn related(daemons: &[Daemon<Scope, Id<{ Kind::Machine }>>], machine: &Id<{ Kind::Machine }>, includes: impl Fn(&Address) -> bool) -> Vec<Daemon<Scope>> {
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
