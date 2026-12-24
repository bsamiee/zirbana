use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::de::{Error, SeqAccess};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::SetPreventDuplicates;

use crate::app::process::Supervision;
use crate::container::Logs;
use crate::names::{UserName, VariableName, text};
use crate::quantities::Size;
use crate::reference::{Id, Kind, Origin, ResourceOptions};
use crate::schema::{builder, record, words};

// --- [VALUES] --------------------------------------------------------------------------

pub const OUTBOX_RELAY: &str = "outbox-relay";

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Native service managed by launchd on macOS or systemd on Linux.", rename = "Daemon", bound = "K: JsonSchema + Default, S: JsonSchema + Default", transform = builder(&["id"]))]
#[serde(bound(deserialize = "K: Deserialize<'de> + Default, S: Deserialize<'de> + Default, O: Default"))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Daemon<K = Supervision, S = Option<Scope>, O = ()> {
    #[schemars(description = "Unique daemon name within its environment. The serialized ID starts with `daemon:`.")]
    pub id: Id<{ Kind::Daemon }>,
    #[schemars(description = "Executable and command arguments.", with = "Vec<String>", length(min = 1))]
    pub command: CommandLine,
    #[schemars(description = "Executable source. Defaults to a program already installed on the host.")]
    #[serde(default)]
    pub binary: Binary = Binary::Present,
    #[schemars(description = "Service manager scope. Defaults to the user scope locally and system scope in named environments.")]
    #[serde(default)]
    pub scope: S,
    #[schemars(description = "Process environment. The default `PATH` is used unless overridden here.")]
    #[serde(default)]
    pub env: BTreeMap<VariableName, String> = BTreeMap::new(),
    #[schemars(description = "Working directory. Defaults to the engine directory for the service's scope.")]
    pub cwd: Option<WorkingDirectory> = None,
    #[schemars(description = "Username for a system service. Defaults to `root`.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "Resource limits for the daemon.")]
    #[serde(default)]
    pub limits: Limits = Limits { .. },
    #[schemars(description = "Daemons that must start before this one.")]
    #[serde_as(as = "SetPreventDuplicates<_>")]
    #[serde(default)]
    pub after: BTreeSet<Id<{ Kind::Daemon }>> = BTreeSet::new(),
    #[schemars(description = "File limits for launchd on macOS. Omit on Linux, where the journal controls retention.")]
    pub logs: Option<Logs> = None,
    #[schemars(description = "Startup, restart, readiness, and shutdown settings.")]
    #[serde(default)]
    pub keep: K,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
    #[schemars(description = "Assigned machine, populated by the placement plan.")]
    #[serde(skip_deserializing, skip_serializing_if = "crate::container::is_undeclared")]
    #[schemars(skip)]
    pub on: O,
}

#[words]
#[schemars(description = "User or system service manager scope.")]
pub enum Scope {
    #[schemars(description = "Run under the current user's service manager.")]
    User,
    #[schemars(description = "Run under the system service manager.")]
    System,
}

#[record(Default)]
#[schemars(description = "Source of the daemon executable.")]
pub enum Binary {
    #[schemars(description = "Use an executable already installed on the host.")]
    #[default]
    Present,
    #[schemars(description = "Upload an executable from the specified file path.", transform = builder(&["file"]))]
    File(String),
}

#[record(Copy, Default)]
#[schemars(description = "Resource limits for a native service.")]
pub struct Limits {
    #[schemars(description = "Maximum memory usage.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Maximum CPU allocation.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Maximum open file descriptors.")]
    pub files: Option<NonZero<u32>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLine {
    pub program: Program,
    pub arguments: Vec<String>,
}

impl<'de> Deserialize<'de> for CommandLine {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("a program and its arguments, as a list of one item at least")
            .seq(|mut words| {
                let program = words.next_element()?.ok_or_else(|| Error::invalid_length(0, &"a program and its arguments"))?;
                let arguments = iter::from_fn(|| words.next_element().transpose()).collect::<Result<_, _>>()?;
                Ok(Self { program, arguments })
            })
            .deserialize(deserializer)
    }
}

impl Serialize for CommandLine {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(iter::once(self.program.as_ref()).chain(self.arguments.iter().map(String::as_str))) }
}

text! {
    Program(
        "a program: a name with no `/`, starting with none of `-`, `@`, `:`, `|`, `+`, and `!`, or a path from `/` ending in the name of a file, holding no control character, quote, \
         `\\`, `*`, `?`, or `[`, no name past 255 bytes, and 1023 bytes at most",
        r#"[^\x00-\x1F\x7F"'\\*?\[]+"#
    ) where |program: &str| match program.rsplit_once('/') {
        Some((_, name)) => is_path(program) && !matches!(name, "" | "." | ".."),
        None => program.len() <= 255 && !program.starts_with(['-', '@', ':', '|', '+', '!']) && !matches!(program, "." | ".." | ";"),
    };
    WorkingDirectory("a folder to run in: a path from `/` with no `..` name and no NUL character, ending in no whitespace, no name past 255 bytes, and 1023 bytes at most", r"[^\x00]+")
        where |path: &str| is_path(path) && !path.ends_with([' ', '\t', '\n', '\r']) && !path.split('/').any(|name| name == "..");
}

impl Program {
    #[must_use]
    pub fn bare(&self) -> Option<&str> { (!self.as_ref().starts_with('/')).then_some(self.as_ref()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_path(text: &str) -> bool { text.starts_with('/') && text.len() <= 1023 && text.split('/').all(|name| name.len() <= 255) }
