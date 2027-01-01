use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use itertools::Itertools;
use zbus_systemd::unit_name_escape;
use zirbana_machine::files::Content;

use self::sections::Setting;
use crate::errors::ServiceError;
use crate::supervision::{Field, Manager, Scope};

// --- [MODULES] -------------------------------------------------------------------------

mod bus;
mod sections;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SYSTEM_UNITS: &str = "/etc/systemd/system";
pub(crate) const USER_UNITS: &str = ".config/systemd/user";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NAMES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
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
    pub fn new(prefix: &str, unit_type: UnitType) -> Self { Self { prefix: prefix.to_owned(), unit_type } }

    pub fn from_path(path: &Path, unit_type: UnitType) -> Self {
        let parts = path.components().filter_map(|part| if let Component::Normal(name) = part { Some(name.as_bytes()) } else { None });
        let bytes = Itertools::intersperse(parts, b"/".as_slice()).flatten().map(|&byte| char::from(byte)).collect::<String>();
        let prefix = Some(unit_name_escape(&bytes)).filter(|prefix| !prefix.is_empty()).unwrap_or(Cow::Borrowed("-"));
        Self::new(&prefix, unit_type)
    }

    pub(crate) fn install_target(&self, scope: Scope) -> Self {
        let target = match (self.unit_type, scope) {
            (UnitType::Timer, _) => "timers",
            (_, Scope::User) => "default",
            (_, Scope::System) => "multi-user",
        };
        Self::new(target, UnitType::Target)
    }

    pub(crate) fn link(&self, folder: &Path, target: &Self) -> PathBuf { folder.join(format!("{target}.wants")).join(self.to_string()) }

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

    pub fn contents(&self) -> Result<String, ServiceError> {
        let directives = || {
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
            Ok(self.options.directives()?.into_iter().chain(definition?).chain(targets).collect::<Vec<_>>())
        };
        directives().map(|directives| UnitFile(directives).to_string()).map_err(|value| refused(&self.name(), value))
    }

    pub(crate) fn files(&self, folder: &Path) -> Result<Vec<(PathBuf, Content)>, ServiceError> {
        let name = self.name();
        let (path, contents) = (folder.join(name.to_string()), self.contents()?);
        let links = self.wanted_by.iter().map(|target| (name.link(folder, target), Content::Link(path.clone())));
        Ok(links.chain([(path.clone(), Content::file(contents, 0o644))]).collect())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropIn {
    pub name: String,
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

#[derive(Debug, Clone, Copy, derive_more::From)]
pub enum Declaration<'unit> {
    Unit(&'unit Unit),
    DropIn(&'unit DropIn),
}

impl Declaration<'_> {
    fn unit(self) -> UnitName {
        match self {
            Self::Unit(unit) => unit.name(),
            Self::DropIn(drop_in) => drop_in.unit.clone(),
        }
    }

    fn files(self, folder: &Path) -> Result<Vec<(PathBuf, Content)>, ServiceError> {
        match self {
            Self::Unit(unit) => unit.files(folder),
            Self::DropIn(drop_in) => Ok(vec![(folder.join(format!("{}.d/{}.conf", drop_in.unit, drop_in.name)), drop_in.content()?)]),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn command_line(words: impl IntoIterator<Item: AsRef<str>>) -> String { format!(":{}", words.into_iter().map(|word| quoted(word.as_ref())).format(" ")) }

fn refused(unit: &UnitName, value: String) -> ServiceError { ServiceError::Unsupported { service: unit.to_string(), field: Field::Text, manager: Manager::Systemd, value } }
fn quoted(word: &str) -> String { serde_json::Value::from(word).to_string().replace('%', "%%") }

fn is_executable(program: &str) -> bool {
    let (folder, name) = program.rsplit_once('/').unwrap_or(("/", program));
    (folder.is_empty() || folder.starts_with('/'))
        && !matches!(name, "" | "." | "..")
        && !program.starts_with(['-', '@', '+', '!', '|'])
        && !program.contains(|character: char| character.is_ascii_control() || matches!(character, '"' | '\'' | '\\'))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use bus::{Job, JobMode, UnitProperties, bus_error, ignore_absence};
pub use bus::{Shutdown, Units};
pub use sections::{
    AutomountUnit, EnvironmentFile, Exec, FileProtection, IoSchedulingClass, KillMode, Limit, MountOptions, MountUnit, NotifyAccess, Percent, ServiceType, ServiceUnit, SliceUnit, StandardOutput,
    TimerUnit, UnitOptions,
};
