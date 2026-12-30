use core::str::FromStr;
use core::{fmt, iter, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use sections::Setting;
use zbus::Variant;
use zbus_systemd::unit_name_escape;
use zirbana_machine::{Machine, files::Content};

use crate::bus::{Bus, Job, JobMode, SYSTEM_UNITS, USER_UNITS};
use crate::errors::ServiceError;
use crate::status::{Execution, ServiceStatus, SystemState};
use crate::supervision::{Field, Manager, Scope};
use crate::supervisor::Supervisor;

// --- [MODULES] -------------------------------------------------------------------------

mod sections;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NAMES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, strum::EnumString)]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum UnitType {
    Automount,
    Device,
    Mount,
    Path,
    Scope,
    Service,
    Slice,
    Socket,
    Swap,
    Target,
    Timer,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{prefix}.{unit_type}")]
pub struct UnitName {
    pub prefix: String,
    pub unit_type: UnitType,
}

impl UnitName {
    #[must_use]
    pub fn new(prefix: &str, unit_type: UnitType) -> Self { Self { prefix: prefix.to_owned(), unit_type } }

    #[must_use]
    pub fn from_path(path: &Path, unit_type: UnitType) -> Self {
        let parts = path.components().filter_map(|part| if let Component::Normal(name) = part { Some(name.as_bytes()) } else { None });
        let bytes = Itertools::intersperse(parts, b"/".as_slice()).flatten().map(|&byte| char::from(byte)).collect::<String>();
        let prefix = Some(unit_name_escape(&bytes)).filter(|prefix| !prefix.is_empty()).unwrap_or(Cow::Borrowed("-"));
        Self::new(&prefix, unit_type)
    }

    fn checked(&self) -> Result<String, String> {
        const LONGEST: usize = 255;
        let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-' | b'_' | b'.' | b'\\' | b'@');
        Some(self.to_string()).filter(|name| !self.prefix.is_empty() && name.len() <= LONGEST && name.bytes().all(is_plain)).ok_or_else(|| self.to_string())
    }
}

impl From<&Self> for UnitName {
    fn from(name: &Self) -> Self { name.clone() }
}

impl From<&Unit> for UnitName {
    fn from(unit: &Unit) -> Self { unit.name() }
}

impl FromStr for UnitName {
    type Err = strum::ParseError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        let (prefix, unit_type) = name.rsplit_once('.').ok_or(strum::ParseError::VariantNotFound)?;
        Ok(Self::new(prefix, unit_type.parse()?))
    }
}

// --- [FILES]

#[derive(Debug)]
pub(crate) struct Directive {
    pub(crate) section: String,
    pub(crate) name: String,
    pub(crate) value: String,
}

#[derive(Debug)]
pub(crate) struct UnitFile(pub(crate) Vec<Directive>);

impl From<&str> for UnitFile {
    fn from(text: &str) -> Self {
        let lines = text.lines().map(|line| line.trim_start_matches('\u{feff}')).filter(|line| !line.trim_start().starts_with(['#', ';'])).map(Cow::Borrowed);
        let joined = lines.coalesce(|line, next| match line.strip_suffix('\\') {
            Some(prefix) if prefix.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2) => Ok(Cow::Owned(format!("{prefix} {next}"))),
            _ => Err((line, next)),
        });
        let directives = joined.scan(String::new(), |section, line| match (line.trim(), line.split_once('=')) {
            (header, _) if header.starts_with('[') && header.ends_with(']') => {
                header.trim_matches(['[', ']']).clone_into(section);
                Some(None)
            }
            (_, Some((name, value))) => Some(Some(Directive { section: section.clone(), name: name.trim().to_owned(), value: value.to_owned() })),
            (_, None) => Some(None),
        });
        Self(directives.flatten().collect())
    }
}

impl fmt::Display for UnitFile {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sections = self.0.chunk_by(|one, next| one.section == next.section);
        let written = sections.map(|directives| {
            let header = directives.first().map_or_default(|directive| directive.section.as_str());
            format!("[{header}]\n{}\n", directives.iter().format_with("\n", |Directive { name, value, .. }, write| write(&format_args!("{name}={value}"))))
        });
        written.format("\n").fmt(formatter)
    }
}

// --- [UNITS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetUnit {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::From)]
pub enum Definition {
    #[from]
    Automount(AutomountUnit),
    #[from]
    Mount(MountUnit),
    #[from(ServiceUnit)]
    Service(Box<ServiceUnit>),
    #[from]
    Slice(SliceUnit),
    #[from]
    Target(TargetUnit),
    #[from]
    Timer(TimerUnit),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub definition: Definition,
    pub options: UnitOptions = UnitOptions { .. },
    pub wanted_by: BTreeSet<UnitName> = BTreeSet::new(),
}

impl Unit {
    #[must_use]
    pub fn name(&self) -> UnitName {
        match &self.definition {
            Definition::Automount(AutomountUnit { r#where, .. }) => UnitName::from_path(r#where, UnitType::Automount),
            Definition::Mount(MountUnit { r#where, .. }) => UnitName::from_path(r#where, UnitType::Mount),
            Definition::Service(unit) => UnitName::new(&unit.name, UnitType::Service),
            Definition::Slice(SliceUnit { name, .. }) => UnitName::new(name, UnitType::Slice),
            Definition::Target(TargetUnit { name }) => UnitName::new(name, UnitType::Target),
            Definition::Timer(TimerUnit { name, .. }) => UnitName::new(name, UnitType::Timer),
        }
    }

    pub fn contents(&self) -> Result<String, ServiceError> { self.file().map(|file| file.to_string()).map_err(|value| refused(&self.name(), value)) }

    pub(crate) fn file(&self) -> Result<UnitFile, String> {
        self.name().checked()?;
        let definition = match &self.definition {
            Definition::Automount(unit) => unit.directives(),
            Definition::Mount(unit) => unit.directives(),
            Definition::Service(unit) => unit.directives(),
            Definition::Slice(unit) => unit.directives(),
            Definition::Target(_) => Ok(Vec::new()),
            Definition::Timer(unit) => unit.directives(),
        };
        let targets = self.wanted_by.encode()?.into_iter().map(|value| Directive { section: "Install".to_owned(), name: "WantedBy".to_owned(), value });
        Ok(UnitFile(self.options.directives()?.into_iter().chain(definition?).chain(targets).collect()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropIn {
    pub unit: UnitName,
    pub options: UnitOptions = UnitOptions { .. },
    pub exec_start: Option<Exec> = None,
    pub exec_start_post: Vec<Exec> = Vec::new(),
    pub exec_reload: Vec<Exec> = Vec::new(),
    pub exec_stop_post: Vec<Exec> = Vec::new(),
}

impl DropIn {
    fn content(&self) -> Result<Content, ServiceError> {
        let encode = || {
            let program = self.exec_start.encode()?;
            let program = program.first().map(|_| String::new()).into_iter().chain(program.iter().cloned()).collect::<Vec<_>>();
            let added = [("ExecStartPost", &self.exec_start_post), ("ExecReload", &self.exec_reload), ("ExecStopPost", &self.exec_stop_post)];
            let added = added.into_iter().map(|(name, commands)| Ok((name, commands.encode()?))).collect::<Result<Vec<_>, String>>()?;
            let commands = iter::once(("ExecStart", program)).chain(added);
            let commands = commands.flat_map(|(name, values)| values.into_iter().map(move |value| Directive { section: "Service".to_owned(), name: name.to_owned(), value }));
            Ok(self.options.directives()?.into_iter().chain(commands).collect::<Vec<_>>())
        };
        match encode().map_err(|value| refused(&self.unit, value))? {
            directives if directives.is_empty() => Ok(Content::Absent),
            directives => Ok(Content::file(UnitFile(directives).to_string(), 0o644)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransientService {
    pub name: String,
    pub exec_start: NEVec<NEVec<String>>,
    pub exec_start_post: Vec<NEVec<String>> = Vec::new(),
    pub exec_stop_post: Vec<NEVec<String>> = Vec::new(),
    pub timeout_start: Option<Duration> = None,
    pub environment: BTreeMap<String, String> = BTreeMap::new(),
    pub after: BTreeSet<UnitName> = BTreeSet::new(),
}

// --- [HOST]

#[derive(Debug)]
pub struct Units<'host> {
    machine: &'host Machine,
    scope: Scope,
    folder: PathBuf,
    bus: Bus,
}

impl<'host> Units<'host> {
    pub async fn connect(machine: &'host Machine, scope: Scope) -> Result<Self, ServiceError> {
        let folder = match scope {
            Scope::User => machine.home().await?.join(USER_UNITS),
            Scope::System => PathBuf::from(SYSTEM_UNITS),
        };
        match Bus::connect(machine, scope, scope.into(), &folder, None).await? {
            Some(bus) => Ok(Self { machine, scope, folder, bus }),
            None => Err(ServiceError::Offline { manager: Manager::Systemd, scope, folder }),
        }
    }

    #[must_use]
    pub fn path(&self, unit: &UnitName) -> PathBuf { self.folder.join(unit.to_string()) }

    // --- [FILES]

    pub async fn are_installed(&self, units: &[Unit]) -> Result<bool, ServiceError> {
        let placements = self.placements(units)?;
        let nodes = self.machine.with_privilege(self.scope.into()).observe::<[u8; 32]>(placements.iter().map(|(path, _)| path.as_path())).await?;
        let are_placed = placements.iter().all(|(path, content)| nodes.get(path).is_some_and(|node| node.matches(content)));
        Ok(are_placed && self.load_failure(units).await?.is_none())
    }

    pub async fn install(&self, units: &[Unit]) -> Result<(), ServiceError> {
        let changed = self.machine.with_privilege(self.scope.into()).place(self.placements(units)?).await?;
        if changed.is_empty() && self.load_failure(units).await?.is_none() {
            return Ok(());
        }
        self.bus.reload_units().await?;
        self.load_failure(units).await?.map_or(Ok(()), Err)
    }

    pub async fn are_overridden(&self, name: &str, drop_ins: &[DropIn]) -> Result<bool, ServiceError> {
        let overrides = self.overrides(name, drop_ins)?;
        let nodes = self.machine.with_privilege(self.scope.into()).observe::<[u8; 32]>(overrides.iter().map(|(path, _)| path.as_path())).await?;
        let are_placed = overrides.iter().all(|(path, content)| nodes.get(path).map_or(matches!(content, Content::Absent), |node| node.matches(content)));
        Ok(are_placed && !self.are_outdated(drop_ins).await?)
    }

    pub async fn override_units(&self, name: &str, drop_ins: &[DropIn]) -> Result<(), ServiceError> {
        let changed = self.machine.with_privilege(self.scope.into()).place(self.overrides(name, drop_ins)?).await?;
        if changed.is_empty() && !self.are_outdated(drop_ins).await? {
            return Ok(());
        }
        self.bus.reload_units().await
    }

    pub async fn enable(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> {
        self.each(units, async |unit| self.bus.link(&unit).await).await?;
        self.bus.reload_units().await
    }

    pub async fn disable(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> {
        self.bus.unlink(units.into_iter().map(|unit| unit.into().to_string()).collect()).await?;
        self.bus.reload_units().await
    }

    pub async fn remove(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> {
        let names = units.into_iter().map(Into::into).collect::<Vec<UnitName>>();
        self.each(&names, async |unit| self.bus.unload(&unit).await).await?;
        self.bus.unlink(names.iter().map(UnitName::to_string).collect()).await?;
        self.machine.with_privilege(self.scope.into()).place(names.iter().map(|name| (self.path(name), Content::Absent))).await?;
        self.bus.reload_units().await
    }

    fn overrides(&self, name: &str, drop_ins: &[DropIn]) -> Result<Vec<(PathBuf, Content)>, ServiceError> {
        drop_ins.iter().map(|drop_in| Ok((self.folder.join(format!("{}.d/{name}.conf", drop_in.unit)), drop_in.content()?))).collect()
    }

    async fn are_outdated(&self, drop_ins: &[DropIn]) -> Result<bool, ServiceError> {
        let statuses = join_all(drop_ins.iter().map(async |drop_in| self.status(&drop_in.unit).await)).await;
        statuses.into_iter().process_results(|mut statuses| statuses.any(|status| status.needs_reload))
    }

    fn placements(&self, units: &[Unit]) -> Result<Vec<(PathBuf, Content)>, ServiceError> {
        let placed = units.iter().map(|unit| {
            let (name, contents) = (unit.name(), unit.contents()?);
            let path = self.path(&name);
            let link = |target: &UnitName| (self.folder.join(format!("{target}.wants")).join(name.to_string()), Content::Link(path.clone()));
            Ok(unit.wanted_by.iter().map(link).chain([(path.clone(), Content::file(contents, 0o644))]).collect::<Vec<_>>())
        });
        placed.flatten_ok().collect()
    }

    async fn load_failure(&self, units: &[Unit]) -> Result<Option<ServiceError>, ServiceError> {
        let checking = units.iter().map(Unit::name).map(async |name| self.bus.load_failure(&name.to_string(), &self.path(&name)).await);
        let outcomes = join_all(checking).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(outcomes.into_iter().flatten().next())
    }

    // --- [ACTIVATION]

    pub async fn status(&self, unit: &UnitName) -> Result<ServiceStatus, ServiceError> { Ok(self.bus.unit_status(&unit.to_string()).await?.unwrap_or_default()) }

    pub async fn start(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> { self.each(units, async |unit| self.bus.activate(Job::Start, &unit).await).await }

    pub async fn restart(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> { self.each(units, async |unit| self.bus.activate(Job::Restart, &unit).await).await }

    pub async fn begin_restart(&self, unit: &UnitName) -> Result<(), ServiceError> { self.bus.begin(Job::Restart, &unit.to_string()).await }

    pub async fn restart_alone(&self, unit: &UnitName) -> Result<(), ServiceError> { self.bus.run_job(Job::Restart, &unit.to_string(), JobMode::IgnoreDependencies).await }

    pub async fn stop(&self, units: impl IntoIterator<Item: Into<UnitName>>) -> Result<(), ServiceError> { self.each(units, async |unit| self.bus.stop_unit(&unit).await).await }

    async fn each<Work: Future<Output = Result<(), ServiceError>>>(&self, units: impl IntoIterator<Item: Into<UnitName>>, work: impl Fn(String) -> Work) -> Result<(), ServiceError> {
        join_all(units.into_iter().map(|unit| work(unit.into().to_string()))).await.into_iter().collect()
    }

    // --- [TRANSIENT_SERVICES]

    pub async fn run(&self, TransientService { name, exec_start, exec_start_post, exec_stop_post, timeout_start, environment, after }: &TransientService) -> Result<(), ServiceError> {
        let timeout = timeout_start.map_or(u64::MAX, |timeout| u64::try_from(timeout.as_micros()).unwrap_or(u64::MAX));
        let commands = |commands: Vec<&NEVec<String>>| {
            let command = |words: &NEVec<String>| (words.first().clone(), words.iter().cloned().collect::<Vec<_>>(), false);
            Variant::from(commands.into_iter().map(command).collect::<Vec<_>>())
        };
        let properties = [
            ("Description", Variant::from(name.as_str())),
            ("After", Variant::from(after.iter().map(UnitName::to_string).collect::<Vec<_>>())),
            ("Type", Variant::from("oneshot")),
            ("RemainAfterExit", Variant::from(true)),
            ("Environment", Variant::from(environment.iter().map(|(variable, value)| format!("{variable}={value}")).collect::<Vec<_>>())),
            ("TimeoutStartUSec", Variant::from(timeout)),
            ("ExecStart", commands(exec_start.iter().collect())),
            ("ExecStartPost", commands(exec_start_post.iter().collect())),
            ("ExecStopPost", commands(exec_stop_post.iter().collect())),
        ];
        self.bus.start_transient(&UnitName::new(name, UnitType::Service).to_string(), properties).await
    }

    pub async fn execution(&self, unit: &UnitName) -> Result<Option<Execution>, ServiceError> { self.bus.execution(&unit.to_string()).await }

    pub async fn unload(&self, unit: &UnitName) -> Result<(), ServiceError> { self.bus.unload(&unit.to_string()).await }

    // --- [SYSTEM]

    pub async fn system_state(&self) -> Result<SystemState, ServiceError> { self.bus.system_state().await }

    pub async fn reboot(&self) -> Result<(), ServiceError> { self.bus.reboot().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn refused(unit: &UnitName, value: String) -> ServiceError { ServiceError::Unsupported { service: unit.to_string(), field: Field::Text, manager: Manager::Systemd, value } }

fn quoted(word: &str) -> String { serde_json::Value::from(word).to_string().replace('%', "%%") }

pub(crate) fn command_line(words: impl IntoIterator<Item: AsRef<str>>) -> String { format!(":{}", words.into_iter().map(|word| quoted(word.as_ref())).format(" ")) }

fn is_executable(program: &str) -> bool {
    let (folder, name) = program.rsplit_once('/').unwrap_or(("/", program));
    (folder.is_empty() || folder.starts_with('/'))
        && !matches!(name, "" | "." | "..")
        && !program.starts_with(['-', '@', '+', '!', '|'])
        && !program.contains(|character: char| character.is_ascii_control() || matches!(character, '"' | '\'' | '\\'))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use sections::{
    AutomountUnit, EnvironmentFile, Exec, FileProtection, IoSchedulingClass, KillMode, Limit, MountOptions, MountUnit, NotifyAccess, Percent, ServiceType, ServiceUnit, SliceUnit, StandardOutput,
    TimerUnit, UnitOptions,
};
