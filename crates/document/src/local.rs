use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::de::{Error as _, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::de::DeserializeAsWrap;
use serde_with::{DeserializeAs, DeserializeFromStr, MapPreventDuplicates, SetPreventDuplicates, serde_as};
use zirbana_types::{Command, Id, Keep, Kind, Lifetime, Refusal, Rule, Scope, Size};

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
    #[schemars(description = "Containers this computer runs.")]
    pub containers: Vec<Container> = Vec::new(),
    #[schemars(description = "Programs the supervisor of this computer runs directly.")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Docker of this computer, as a writer departs from the engine's own choices.")]
#[serde(deny_unknown_fields)]
pub struct Docker {
    #[schemars(description = "Processors of the Linux guest of a Mac: every processor of the Mac unless stated.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory of the Linux guest of a Mac: half the Mac's unless stated.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "When Docker starts, where the engine starts it on first use otherwise.")]
    pub start: Option<DockerStart> = None,
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A Docker container for any purpose, with a lifetime.")]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, O: Default"))]
#[schemars(rename = "Container", bound = "K: JsonSchema + Default")]
#[schemars(extend("x-zirbana" = { "builder": { "name": "container", "module": "zirbana", "positional": ["id"] } }))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Container<K = Keep, O = ()> {
    #[schemars(description = "Identity of this container: `container:` and the name its writer chose.")]
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Container }>,
    #[schemars(description = "Image it runs.")]
    pub image: String,
    #[schemars(description = "Arguments that replace its image's command, run through its image's entrypoint.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub command: Option<Command> = None,
    #[schemars(description = "Each variable its image reads, with its value.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<Variable, Text>")]
    #[serde(default)]
    pub env: BTreeMap<String, String> = BTreeMap::new(),
    #[schemars(description = "When it stops existing: stable unless stated.")]
    #[serde(default)]
    pub lifetime: Lifetime = Lifetime::Stable,
    #[schemars(description = "How it is kept running.")]
    #[serde(default)]
    pub keep: K,
    #[schemars(description = "Port it listens on, which a route to it and a `ready` probe naming no port reach.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Its output, which Docker writes and rotates.")]
    #[serde(default)]
    pub logs: ContainerLogs = ContainerLogs { .. },
    #[schemars(description = "Machine it runs on, which the resolver decides.")]
    #[serde(skip)]
    #[schemars(skip)]
    pub on: O,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Output of a container, which Docker's `json-file` driver writes to files it rotates.")]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
#[expect(clippy::struct_field_names, reason = "Each field is the key of the `json-file` option it sets, `max-size` and `max-file`, as the daemon's `Logs` names its size")]
pub struct ContainerLogs {
    #[schemars(description = "Size at which a file rotates: 50 MB unless stated.")]
    pub max_size: Size = Logs::SIZE,
    #[schemars(description = "Files Docker keeps, the one it writes among them: 5 unless stated.")]
    pub max_files: NonZero<u32> = NonZero::new(5).unwrap(),
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.")]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, S: Deserialize<'de> + Default, O: Default"))]
#[schemars(rename = "Daemon", bound = "K: JsonSchema + Default, S: JsonSchema + Default")]
#[schemars(extend("x-zirbana" = { "builder": { "name": "daemon", "module": "zirbana", "positional": ["id"] } }))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Daemon<K = Keep, S = Option<Scope>, O = ()> {
    #[schemars(description = "Identity of this daemon: `daemon:` and the name its writer chose.")]
    #[schemars(extend("x-zirbana" = "identity"))]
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
    #[schemars(description = "Its output.")]
    #[serde(default)]
    pub logs: Logs = Logs { .. },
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
    Bare(String),
    Absolute(String),
}

impl FromStr for Program {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let plain = !s.contains(|character: char| character.is_ascii_control() || matches!(character, '"' | '\'' | '\\' | '*' | '?' | '['));
        let program = match (plain, s.rsplit_once('/')) {
            (false, _) | (true, Some((_, "" | "." | ".."))) => None,
            (true, Some(_)) if rooted(s) => Some(Self::Absolute(s.to_owned())),
            (true, None) if s.len() <= 255 && !matches!(s, "" | "." | ".." | ";") && !s.starts_with(['-', '@', ':', '|', '+', '!']) => Some(Self::Bare(s.to_owned())),
            (true, Some(_) | None) => None,
        };
        program.ok_or_else(|| Refusal::Value { rule: Rule::Program, found: s.to_owned() })
    }
}

impl AsRef<str> for Program {
    fn as_ref(&self) -> &str {
        match self {
            Self::Bare(text) | Self::Absolute(text) => text,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(description = "A folder a daemon runs in: a path from `/` with no `..` name, no NUL character, and no whitespace at its end.")]
pub struct WorkingDirectory(String);

impl FromStr for WorkingDirectory {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let kept = rooted(s) && held(s) && !s.ends_with([' ', '\t', '\n', '\r']) && !s.split('/').any(|name| matches!(name, ".."));
        kept.then(|| Self(s.to_owned())).ok_or_else(|| Refusal::Value { rule: Rule::WorkingDirectory, found: s.to_owned() })
    }
}

impl AsRef<str> for WorkingDirectory {
    fn as_ref(&self) -> &str { &self.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, Serialize, JsonSchema)]
#[schemars(description = "Name of a variable a daemon reads: an ASCII letter or `_`, then ASCII letters, digits, and `_`.")]
#[serde(transparent)]
pub struct VariableName(String);

impl FromStr for VariableName {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let named = matches!(s.as_bytes(), [first, rest @ ..] if (first.is_ascii_alphabetic() || *first == b'_') && rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_'));
        named.then(|| Self(s.to_owned())).ok_or_else(|| Refusal::Value { rule: Rule::VariableName, found: s.to_owned() })
    }
}

impl AsRef<str> for VariableName {
    fn as_ref(&self) -> &str { &self.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, JsonSchema)]
#[schemars(description = "Name of the user a daemon runs as.")]
pub struct UserName(String);

impl FromStr for UserName {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let numeric = s.strip_prefix('-').unwrap_or(s).bytes().all(|byte| byte.is_ascii_digit());
        let marked = s.contains(|character: char| character.is_ascii_control() || matches!(character, ':' | '/'));
        let kept = !numeric && !marked && !matches!(s, "." | "..") && !s.starts_with(' ') && !s.ends_with(' ');
        kept.then(|| Self(s.to_owned())).ok_or_else(|| Refusal::Value { rule: Rule::UserName, found: s.to_owned() })
    }
}

impl AsRef<str> for UserName {
    fn as_ref(&self) -> &str { &self.0 }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "Where a daemon's program comes from.")]
#[serde(rename_all = "lowercase")]
pub enum Binary {
    #[schemars(description = "Present on its host.")]
    #[default]
    Present,
    #[schemars(description = "A file the engine uploads, by its path.")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "file", "module": "zirbana", "positional": ["file"] } }))]
    File(String),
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
#[schemars(description = "Output of a daemon, written to a file `tend` rotates, keeping four rotated copies.")]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Logs {
    #[schemars(description = "Size at which the file rotates: 50 MB unless stated.")]
    pub max_size: Size = Self::SIZE,
}

impl Logs {
    const SIZE: Size = Size(NonZero::new(50_000_000).unwrap());
}

// --- [DECODERS] ------------------------------------------------------------------------

struct Text;

impl<'de> DeserializeAs<'de, String> for Text {
    fn deserialize_as<D>(deserializer: D) -> Result<String, D::Error>
    where D: Deserializer<'de> {
        let text = String::deserialize(deserializer)?;
        if held(&text) { Ok(text) } else { Err(D::Error::custom(Refusal::Value { rule: Rule::Text, found: text })) }
    }
}

impl<'de> DeserializeAs<'de, Command> for Text {
    fn deserialize_as<D>(deserializer: D) -> Result<Command, D::Error>
    where D: Deserializer<'de> {
        let words = <Vec<Self> as DeserializeAs<'de, Vec<String>>>::deserialize_as(deserializer)?;
        NEVec::try_from_vec(words).ok_or_else(|| D::Error::invalid_length(0, &"a command of one word at least"))
    }
}

struct Variable;

impl<'de> DeserializeAs<'de, String> for Variable {
    fn deserialize_as<D>(deserializer: D) -> Result<String, D::Error>
    where D: Deserializer<'de> {
        let name = String::deserialize(deserializer)?;
        if !name.is_empty() && !name.contains('=') && held(&name) { Ok(name) } else { Err(D::Error::custom(Refusal::Value { rule: Rule::ContainerVariable, found: name })) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn rooted(path: &str) -> bool { path.starts_with('/') && path.len() <= 1023 && path.split('/').all(|name| name.len() <= 255) }

fn held(text: &str) -> bool { !text.contains('\0') }
