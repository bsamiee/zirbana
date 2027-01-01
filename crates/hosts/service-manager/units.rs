use core::iter;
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

impl Directive {
    pub(crate) fn read(text: &str) -> Vec<Self> {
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
            (_, Some((name, value))) => Some(Some(Self { section: section.clone(), name: name.trim().to_owned(), value: value.to_owned() })),
            (_, None) => Some(None),
        });
        directives.flatten().collect()
    }
}

// --- [UNITS]

macro_rules! definitions {
    ($($kind:ident($unit:ident) is $name:ident by $field:ident),+ $(,)?) => {
        #[derive(Debug, Clone, PartialEq, Eq, derive_more::From)]
        pub enum Definition {
            $(#[from($unit)] $kind(Box<$unit>)),+
        }

        impl Definition {
            fn name(&self) -> UnitName {
                match self { $(Self::$kind(unit) => UnitName::$name(&unit.$field, UnitType::$kind)),+ }
            }

            fn directives(&self) -> Result<Vec<Directive>, String> {
                match self { $(Self::$kind(unit) => unit.directives()),+ }
            }
        }
    };
}

definitions! {
    Automount(AutomountUnit) is from_path by r#where,
    Mount(MountUnit) is from_path by r#where,
    Service(ServiceUnit) is new by name,
    Slice(SliceUnit) is new by name,
    Target(TargetUnit) is new by name,
    Timer(TimerUnit) is new by name,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub definition: Definition,
    pub options: UnitOptions = UnitOptions { .. },
    pub wanted_by: BTreeSet<UnitName> = BTreeSet::new(),
}

impl Unit {
    pub fn name(&self) -> UnitName { self.definition.name() }

    pub fn contents(&self) -> Result<String, ServiceError> {
        let (name, install) = (self.name(), directives("Install", [("WantedBy", self.wanted_by.encode())]));
        written(&name, [name.checked().map(|_| Vec::new()), self.options.directives(), self.definition.directives(), install])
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
        let Self { exec_start, exec_start_post, exec_reload, exec_stop_post, .. } = self;
        let cleared = exec_start.iter().map(|_| String::new()).collect();
        let commands = [("ExecStartPost", exec_start_post), ("ExecReload", exec_reload), ("ExecStopPost", exec_stop_post)].map(|(name, commands)| (name, commands.encode()));
        let commands = iter::chain([("ExecStart", Ok(cleared)), ("ExecStart", exec_start.encode())], commands);
        let text = written(&self.unit, [self.options.directives(), directives("Service", commands)])?;
        Ok(if text.is_empty() { Content::Absent } else { Content::file(text, 0o644) })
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

fn quoted(word: &str) -> String { serde_json::Value::from(word).to_string().replace('%', "%%") }

fn directives<'name>(section: &str, settings: impl IntoIterator<Item = (&'name str, Result<Vec<String>, String>)>) -> Result<Vec<Directive>, String> {
    let directive = |name: &str, value| Directive { section: section.to_owned(), name: name.to_owned(), value };
    settings.into_iter().map(|(name, values)| Ok(values?.into_iter().map(move |value| directive(name, value)))).flatten_ok().collect()
}

fn written<const N: usize>(unit: &UnitName, sections: [Result<Vec<Directive>, String>; N]) -> Result<String, ServiceError> {
    let directives = sections.into_iter().flatten_ok().collect::<Result<Vec<_>, _>>();
    let directives = directives.map_err(|value| ServiceError::Unsupported { service: unit.to_string(), field: Field::Text, manager: Manager::Systemd, value })?;
    let sections = directives.chunk_by(|one, next| one.section == next.section).map(|directives| {
        let header = directives.first().map_or_default(|directive| directive.section.as_str());
        format!("[{header}]\n{}\n", directives.iter().format_with("\n", |Directive { name, value, .. }, write| write(&format_args!("{name}={value}"))))
    });
    Ok(sections.collect::<Vec<_>>().join("\n"))
}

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
    TargetUnit, TimerUnit, UnitOptions,
};
