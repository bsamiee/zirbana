use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use nutype::nutype;
use schemars::JsonSchema;
use serde::de::{Error, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::de::DeserializeAsWrap;
use serde_with::{DeserializeFromStr, MapPreventDuplicates, SetPreventDuplicates, serde_as};

use crate::app::process::Supervision;
use crate::container::Logs;
use crate::decoding::Text;
use crate::errors::InvalidValue;
use crate::names::{UserName, VariableName, text_schema};
use crate::quantities::Size;
use crate::reference::{Id, Kind};
use crate::schema::Annotation;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const FILE_NAME_LENGTH: usize = 255;

pub(crate) const PATH_LENGTH: usize = 1023;

pub const OUTBOX_RELAY: &str = "outbox-relay";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Native service managed by launchd on macOS or systemd on Linux.")]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, S: Deserialize<'de> + Default, O: Default"))]
#[schemars(rename = "Daemon", bound = "K: JsonSchema + Default, S: JsonSchema + Default")]
#[schemars(transform = Annotation::Builder { name: "daemon", module: "zirbana", positional: vec!["id"] })]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Daemon<K = Supervision, S = Option<Scope>, O = ()> {
    #[schemars(description = "Unique daemon name within its environment. The serialized ID starts with `daemon:`.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Daemon }>,
    #[schemars(description = "Executable and command arguments.")]
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: CommandLine,
    #[schemars(description = "Executable source. Defaults to a program already installed on the host.")]
    #[serde(default)]
    pub binary: Binary = Binary::Present,
    #[schemars(description = "Service manager scope. Defaults to the user scope locally and system scope in named environments.")]
    #[serde(default)]
    pub scope: S,
    #[schemars(description = "Process environment. The default `PATH` is used unless overridden here.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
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
    #[serde_as(deserialize_as = "SetPreventDuplicates<_>")]
    #[serde(default)]
    pub after: BTreeSet<Id<{ Kind::Daemon }>> = BTreeSet::new(),
    #[schemars(description = "File limits for launchd on macOS. Omit on Linux, where the journal controls retention.")]
    #[schemars(with = "Logs")]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub logs: Option<Logs> = None,
    #[schemars(description = "Startup, restart, readiness, and shutdown settings.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Assigned machine, populated by the placement plan.")]
    #[serde(skip_deserializing, skip_serializing_if = "crate::container::is_undeclared")]
    #[schemars(skip)]
    pub on: O,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "User or system service manager scope.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Scope {
    #[schemars(description = "Run under the current user's service manager.")]
    User,
    #[schemars(description = "Run under the system service manager.")]
    System,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Source of the daemon executable.")]
#[serde(rename_all = "lowercase")]
pub enum Binary {
    #[schemars(description = "Use an executable already installed on the host.")]
    #[default]
    Present,
    #[schemars(description = "Upload an executable from the specified file path.")]
    #[schemars(transform = Annotation::Builder { name: "file", module: "zirbana", positional: vec!["file"] })]
    File(#[serde_as(deserialize_as = "Text")] String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Resource limits for a native service.")]
#[serde(deny_unknown_fields)]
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

struct Line;

impl<'de> Visitor<'de> for Line {
    type Value = CommandLine;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("a program and its arguments, as a list of one item at least") }

    fn visit_seq<A>(self, mut seq: A) -> Result<CommandLine, A::Error>
    where A: SeqAccess<'de> {
        let program = seq.next_element()?.ok_or_else(|| A::Error::invalid_length(0, &self))?;
        let arguments = iter::from_fn(|| seq.next_element::<DeserializeAsWrap<String, Text>>().transpose()).map(|argument| argument.map(DeserializeAsWrap::into_inner));
        Ok(CommandLine { program, arguments: arguments.collect::<Result<_, _>>()? })
    }
}

impl<'de> Deserialize<'de> for CommandLine {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_seq(Line)
    }
}

impl Serialize for CommandLine {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_seq(iter::once(self.program.as_ref()).chain(self.arguments.iter().map(String::as_str))) }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr)]
pub struct Program(Cow<'static, str>);

impl Program {
    #[must_use]
    pub const fn absolute(path: &'static str) -> Self {
        assert!(is_rooted(path.as_bytes(), true) && has_final_name(path.as_bytes()), "a path from `/` a supervisor runs");
        Self(Cow::Borrowed(path))
    }

    #[must_use]
    pub fn bare(&self) -> Option<&str> { (!self.0.starts_with('/')).then_some(self.as_ref()) }
}

impl FromStr for Program {
    type Err = InvalidValue;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let kept = match s.as_bytes() {
            text @ [b'/', ..] => is_rooted(text, true) && has_final_name(text),
            [] | [b'.' | b';'] | [b'.', b'.'] | [b'-' | b'@' | b':' | b'|' | b'+' | b'!', ..] => false,
            text => text.len() <= FILE_NAME_LENGTH && text.iter().all(|&byte| byte != b'/' && is_plain(byte)),
        };
        let expected = || {
            format!(
                "a program: a non-empty name with no `/` that starts with none of `-`, `@`, `:`, `|`, `+`, and `!` and is none of `.`, `..`, and `;`, or a \
                 path from `/` that ends in none of `/`, `/.`, and `/..`, holding no control character, quote, `\\`, `*`, `?`, or `[`, no name past \
                 {FILE_NAME_LENGTH} bytes, and {PATH_LENGTH} bytes at most"
            )
        };
        kept.then(|| Self(Cow::Owned(s.to_owned()))).ok_or_else(|| InvalidValue::new(expected(), s))
    }
}

impl AsRef<str> for Program {
    fn as_ref(&self) -> &str { &self.0 }
}

#[nutype(validate(with = validate_directory, error = InvalidValue), derive(Debug, Clone, PartialEq, Eq, AsRef, FromStr), derive_unchecked(DeserializeFromStr, serde::Serialize))]
pub struct WorkingDirectory(String);

text_schema! {
    WorkingDirectory as "WorkingDirectory" { inline: false, "description": "A folder a daemon runs in: a path from `/` with no `..` name, no NUL character, and no whitespace at its end." },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn validate_directory(path: &str) -> Result<(), InvalidValue> {
    let kept = is_rooted(path.as_bytes(), false) && !path.contains('\0') && !path.ends_with([' ', '\t', '\n', '\r']) && !path.split('/').any(|name| name == "..");
    kept.ok_or_else(|| {
        InvalidValue::new(
            format!("a folder to run in: a path from `/` with no `..` name and no NUL character, ending in no whitespace, no name past {FILE_NAME_LENGTH} bytes, and {PATH_LENGTH} bytes at most"),
            path,
        )
    })
}

const fn is_rooted(text: &[u8], program: bool) -> bool {
    const fn length(bytes: &[u8], start: usize, program: bool) -> Option<usize> {
        match bytes {
            [] => Some(start),
            [b'/'] => Some(0),
            [byte] if start < FILE_NAME_LENGTH && (!program || is_plain(*byte)) => Some(start + 1),
            [_] => None,
            _ => {
                let (left, right) = bytes.split_at(bytes.len() / 2);
                match length(left, start, program) {
                    Some(at) => length(right, at, program),
                    None => None,
                }
            }
        }
    }
    matches!(text, [b'/', ..]) && text.len() <= PATH_LENGTH && length(text, 0, program).is_some()
}

const fn has_final_name(text: &[u8]) -> bool { !matches!(text, [.., b'/'] | [.., b'/', b'.'] | [.., b'/', b'.', b'.']) }

const fn is_plain(byte: u8) -> bool { !byte.is_ascii_control() && !matches!(byte, b'"' | b'\'' | b'\\' | b'*' | b'?' | b'[') }
