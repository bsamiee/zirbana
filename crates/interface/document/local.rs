use core::num::NonZero;
use core::ops::Deref;
use core::str::FromStr;
use core::{fmt, iter};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use nutype::nutype;
use oci_spec::distribution::{ParseError, Reference};
use schemars::JsonSchema;
use serde::de::{Error, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_with::de::DeserializeAsWrap;
use serde_with::{DeserializeAs, DeserializeFromStr, MapPreventDuplicates, SetPreventDuplicates, serde_as};

use crate::decode::described;
use crate::refusal::{FILE_NAME_LENGTH, PATH_LENGTH};
use crate::{ContainerVariable, Id, Keep, Kind, Lifetime, Refusal, Role, Rule, Scope, Size, Text, VariableName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "When Docker of this computer starts, as a writer departs from its start on first use.")]
#[serde(rename_all = "lowercase")]
pub enum DockerStart {
    #[schemars(description = "With its user's login.")]
    Login,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "What runs on this computer, the one implied machine of the environment every backend has.")]
#[serde(default, deny_unknown_fields)]
pub struct Local {
    #[schemars(description = "Docker of this computer: the size of the Linux guest of a Mac, and when Docker starts.")]
    pub docker: Docker = Docker { .. },
    #[schemars(description = "Server-start settings for PostgreSQL instances on this computer.")]
    pub postgres: BTreeMap<String, crate::postgres::Setting> = BTreeMap::new(),
    #[schemars(description = "Containers this computer runs.")]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs the supervisor of this computer runs directly.")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Docker of this computer, as a writer departs from the engine's own choices.")]
#[serde(deny_unknown_fields)]
pub struct Docker {
    #[schemars(description = "Processors for the Linux guest on macOS. Lima chooses the initial count when omitted.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory for the Linux guest on macOS. Lima chooses the initial size when omitted.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "When Docker starts, where the engine starts it on first use otherwise.")]
    pub start: Option<DockerStart> = None,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A Docker container for any purpose, with a lifetime.")]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, O: Default, I: From<Reference>"))]
#[schemars(rename = "Container", bound = "K: JsonSchema + Default")]
#[schemars(transform = Role::Builder { name: "container", module: "zirbana", positional: vec!["id"] })]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Container<K = Keep, O = (), I = Reference> {
    #[schemars(description = "Identity of this container: `container:` and the name its writer chose.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::Container }>,
    #[schemars(description = "Image it runs.")]
    #[schemars(with = "String")]
    #[serde_as(deserialize_as = "Pulled")]
    pub image: I,
    #[schemars(description = "Arguments that replace its image's command, run through its image's entrypoint.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub command: Option<NEVec<String>> = None,
    #[schemars(description = "Each variable its image reads, with its value.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
    #[serde(default)]
    pub env: BTreeMap<ContainerVariable, String> = BTreeMap::new(),
    #[schemars(description = "When it stops existing: stable unless stated.")]
    #[serde(default)]
    pub lifetime: Lifetime = Lifetime::Stable,
    #[schemars(description = "How it is kept running.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Port it listens on, which a route to it and a `ready` probe naming no port reach.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Its output, which Docker's `json-file` driver writes and rotates.")]
    #[serde(default)]
    pub logs: Logs = Logs { .. },
    #[schemars(description = "Machine it runs on, which the resolver decides.")]
    #[serde(skip)]
    #[schemars(skip)]
    pub on: O,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.")]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, S: Deserialize<'de> + Default, O: Default"))]
#[schemars(rename = "Daemon", bound = "K: JsonSchema + Default, S: JsonSchema + Default")]
#[schemars(transform = Role::Builder { name: "daemon", module: "zirbana", positional: vec!["id"] })]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Daemon<K = Keep, S = Option<Scope>, O = ()> {
    #[schemars(description = "Identity of this daemon: `daemon:` and the name its writer chose.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::Daemon }>,
    #[schemars(description = "Program and its arguments.")]
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: CommandLine,
    #[schemars(description = "Where its program comes from: present on its host unless stated.")]
    #[serde(default)]
    pub binary: Binary = Binary::Present,
    #[schemars(description = "Whose supervisor runs it, where its environment decides otherwise: its user's in `local`, and the system's on a \
        machine.")]
    #[serde(default)]
    pub scope: S,
    #[schemars(description = "Each variable it reads, with its value: `PATH` alone unless stated, which a stated `PATH` replaces.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Text>")]
    #[serde(default)]
    pub env: BTreeMap<VariableName, String> = BTreeMap::new(),
    #[schemars(description = "Folder it runs in: its scope's engine folder unless stated.")]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub cwd: Option<WorkingDirectory> = None,
    #[schemars(description = "User it runs as, under system scope: root unless stated.")]
    pub user: Option<UserName> = None,
    #[schemars(description = "Resources it may hold.")]
    #[serde(default)]
    pub limits: Limits = Limits { .. },
    #[schemars(description = "Daemons it starts after.")]
    #[serde_as(deserialize_as = "SetPreventDuplicates<_>")]
    #[serde(default)]
    pub after: BTreeSet<Id<{ Kind::Daemon }>> = BTreeSet::new(),
    #[schemars(description = "File limits for launchd on macOS. Omit on Linux, where the journal controls retention.")]
    #[schemars(with = "Logs")]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    pub logs: Option<Logs> = None,
    #[schemars(description = "How it is kept running.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Machine it runs on, which the resolver decides.")]
    #[serde(skip)]
    #[schemars(skip)]
    pub on: O,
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
        let mut arguments = iter::from_fn(|| seq.next_element::<DeserializeAsWrap<String, Text>>().transpose()).map(|argument| argument.map(DeserializeAsWrap::into_inner));
        Ok(CommandLine { program, arguments: arguments.try_collect()? })
    }
}

impl<'de> Deserialize<'de> for CommandLine {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_seq(Line)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr)]
pub enum Program {
    Bare(Bare),
    Absolute(Absolute),
}

impl Program {
    #[must_use]
    pub const fn absolute(path: &'static str) -> Self {
        assert!(rooted(path.as_bytes(), true) && ended(path.as_bytes()), "a path from `/` that `Rule::Program` holds");
        Self::Absolute(Absolute(Cow::Borrowed(path)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bare(Cow<'static, str>);

impl Deref for Bare {
    type Target = str;

    fn deref(&self) -> &str { &self.0 }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Absolute(Cow<'static, str>);

impl Deref for Absolute {
    type Target = str;

    fn deref(&self) -> &str { &self.0 }
}

impl FromStr for Program {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let text = s.as_bytes();
        match text {
            [b'/', ..] if rooted(text, true) && ended(text) => Ok(Self::Absolute(Absolute(Cow::Owned(s.to_owned())))),
            [] | [b'.' | b';'] | [b'.', b'.'] | [b'-' | b'@' | b':' | b'|' | b'+' | b'!', ..] => Err(Refusal::Value { rule: Rule::Program, found: s.to_owned() }),
            _ if text.len() <= FILE_NAME_LENGTH && text.iter().all(|&byte| byte != b'/' && plain(byte)) => Ok(Self::Bare(Bare(Cow::Owned(s.to_owned())))),
            _ => Err(Refusal::Value { rule: Rule::Program, found: s.to_owned() }),
        }
    }
}

impl AsRef<str> for Program {
    fn as_ref(&self) -> &str {
        match self {
            Self::Bare(Bare(text)) | Self::Absolute(Absolute(text)) => text,
        }
    }
}

#[nutype(validate(with = directory, error = Refusal), constructor(visibility = pub(crate)), derive(Debug, Clone, PartialEq, Eq, AsRef))]
pub struct WorkingDirectory(String);

#[nutype(
    validate(with = user, error = Refusal),
    default = "root",
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Default, FromStr),
    derive_unchecked(DeserializeFromStr)
)]
pub struct UserName(String);

described! {
    WorkingDirectory => "A folder a daemon runs in: a path from `/` with no `..` name, no NUL character, and no whitespace at its end.",
    UserName => "Name of a user of a host: one a daemon runs as, or one a machine is reached as.",
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Where a daemon's program comes from.")]
#[serde(rename_all = "lowercase")]
pub enum Binary {
    #[schemars(description = "Present on its host.")]
    #[default]
    Present,
    #[schemars(description = "A file the engine uploads, by its path.")]
    #[schemars(transform = Role::Builder { name: "file", module: "zirbana", positional: vec!["file"] })]
    File(#[serde_as(deserialize_as = "Text")] String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Resources a daemon may hold.")]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[schemars(description = "Memory it may hold.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Processors it may use.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Files it may hold open.")]
    pub files: Option<NonZero<u32>> = None,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Log file limits for a Docker container or a launchd job.")]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
#[expect(clippy::struct_field_names, reason = "Each field is the key of the `json-file` option it sets, `max-size` and `max-file`")]
pub struct Logs {
    #[schemars(description = "Size at which a file rotates: 50 MB unless stated.")]
    pub max_size: Size = Size(NonZero::new(50_000_000).unwrap()),
    #[schemars(description = "Maximum number of files including the active log. By default only the active log remains.")]
    pub max_files: NonZero<u32> = NonZero::<u32>::MIN,
}

// --- [CODECS] --------------------------------------------------------------------------

struct Pulled;

impl<'de, I> DeserializeAs<'de, I> for Pulled
where I: From<Reference>
{
    fn deserialize_as<D>(deserializer: D) -> Result<I, D::Error>
    where D: Deserializer<'de> {
        let text = String::deserialize(deserializer)?;
        referenced(&text).map(I::from).map_err(D::Error::custom)
    }
}

impl<'de> DeserializeAs<'de, WorkingDirectory> for Text {
    fn deserialize_as<D>(deserializer: D) -> Result<WorkingDirectory, D::Error>
    where D: Deserializer<'de> {
        let text = <Self as DeserializeAs<'de, String>>::deserialize_as(deserializer)?;
        WorkingDirectory::try_new(text).map_err(D::Error::custom)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn directory(path: &str) -> Result<(), Refusal> {
    let kept = rooted(path.as_bytes(), false) && !path.ends_with([' ', '\t', '\n', '\r']) && !path.split('/').any(|name| name == "..");
    kept.ok_or_else(|| Refusal::Value { rule: Rule::WorkingDirectory, found: path.to_owned() })
}

fn user(name: &str) -> Result<(), Refusal> {
    let numeric = name.strip_prefix('-').unwrap_or(name).bytes().all(|byte| byte.is_ascii_digit());
    let marked = name.contains(|character: char| character.is_ascii_control() || matches!(character, ':' | '/'));
    let kept = !numeric && !marked && !matches!(name, "." | "..") && !name.starts_with(' ') && !name.ends_with(' ');
    kept.ok_or_else(|| Refusal::Value { rule: Rule::UserName, found: name.to_owned() })
}

const fn plain(byte: u8) -> bool { !byte.is_ascii_control() && !matches!(byte, b'"' | b'\'' | b'\\' | b'*' | b'?' | b'[') }

const fn rooted(text: &[u8], program: bool) -> bool {
    const fn length(bytes: &[u8], start: usize, program: bool) -> Option<usize> {
        match bytes {
            [] => Some(start),
            [b'/'] => Some(0),
            [byte] if start < FILE_NAME_LENGTH && (!program || plain(*byte)) => Some(start + 1),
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

const fn ended(text: &[u8]) -> bool { !matches!(text, [.., b'/'] | [.., b'/', b'.'] | [.., b'/', b'.', b'.']) }

pub(crate) fn referenced(text: &str) -> Result<Reference, Refusal> {
    text.parse::<Reference>().map_err(|error| match error {
        ParseError::DigestInvalidFormat
        | ParseError::DigestInvalidLength
        | ParseError::DigestUnsupported
        | ParseError::NameContainsUppercase
        | ParseError::NameEmpty
        | ParseError::NameTooLong
        | ParseError::ReferenceInvalidFormat
        | ParseError::TagInvalidFormat => Refusal::Value { rule: Rule::Image, found: text.to_owned() },
    })
}
