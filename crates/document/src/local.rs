//! `local`, the environment of this computer: Docker's settings here, and the containers and daemons a writer declares in it.

use core::num::NonZero;
use core::str::FromStr;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Error as _, MapAccess, SeqAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeFromStr, MapPreventDuplicates, SetPreventDuplicates, serde_as};
use zirbana_types::{Command, ExternallyTagged, Id, Keep, Kind, Lifetime, Object, Refusal, Rule, Size, Tagged, Word};

/// What runs on this computer, the one implied machine of the environment every backend has.
#[serde_as]
#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Local {
    /// Docker of this computer: the size of the Linux guest of a Mac, and when Docker starts.
    #[serde_as(deserialize_as = "Object<Docker>")]
    pub docker: Docker = Docker { .. },
    /// Containers this computer runs.
    #[serde_as(deserialize_as = "Vec<Object<Container>>")]
    pub containers: Vec<Container> = Vec::new(),
    /// Programs the supervisor of this computer runs directly.
    #[serde_as(deserialize_as = "Vec<Object<Daemon>>")]
    pub daemons: Vec<Daemon> = Vec::new(),
}

/// Docker of this computer, as a writer departs from the engine's own choices.
#[serde_as]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Docker {
    /// Processors of the Linux guest of a Mac.
    pub cpus: Option<NonZero<u16>> = None,
    /// Memory of the Linux guest of a Mac.
    pub memory: Option<Size> = None,
    /// When Docker starts, where the engine starts it on first use otherwise.
    #[serde_as(deserialize_as = "Option<Word<DockerStart>>")]
    pub start: Option<DockerStart> = None,
}

/// When Docker of this computer starts, as a writer departs from its start on first use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DockerStart {
    /// With its user's login.
    Login,
}

/// A Docker container for any purpose, with a lifetime.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, O: Deserialize<'de> + Default"))]
#[schemars(rename = "Container", bound = "K: JsonSchema + Default, O: JsonSchema + Default")]
#[schemars(extend("x-zirbana" = { "builder": { "name": "container", "module": "zirbana", "positional": ["id"] } }))]
// `K` and `O` are its `keep` and its machine as a stage holds them: as stated, or as the resolver decides them (decision 386).
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, and the tests of decode construct every one")]
pub struct Container<K = Keep, O = Option<Id<{ Kind::Machine }>>> {
    /// Identity of this container: `container:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Container }>,
    /// Image it runs.
    pub image: String,
    /// Arguments that replace its image's command, run through its image's entrypoint.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub command: Option<Command> = None,
    /// Each variable its image reads, with its value.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub env: BTreeMap<String, String> = BTreeMap::new(),
    /// When it stops existing.
    #[serde(default)]
    pub lifetime: Lifetime = Lifetime::Stable,
    /// How it is kept running.
    #[serde_as(deserialize_as = "Object<K>")]
    #[serde(default)]
    pub keep: K,
    /// Port it listens on, which a route to it and a `ready` probe naming no port reach.
    pub port: Option<NonZero<u16>> = None,
    /// Machine of its environment it runs on, where it runs on its environment's own otherwise.
    #[serde(default)]
    pub on: O,
}

/// A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.
// `K`, `S`, and `O` are its `keep`, its scope, and its machine as a stage holds them: as stated, or as the resolver decides them (decision 386).
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, S: Default, Option<Word<Scope>>: serde_with::DeserializeAs<'de, S>, O: Deserialize<'de> + Default"))]
#[schemars(rename = "Daemon", bound = "K: JsonSchema + Default, S: JsonSchema + Default, O: JsonSchema + Default")]
#[schemars(extend("x-zirbana" = { "builder": { "name": "daemon", "module": "zirbana", "positional": ["id"] } }))]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, and the tests of decode construct every one")]
pub struct Daemon<K = Keep, S = Option<Scope>, O = Option<Id<{ Kind::Machine }>>> {
    /// Identity of this daemon: `daemon:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Daemon }>,
    /// Program and its arguments.
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: CommandLine,
    /// Where its program comes from.
    #[serde_as(deserialize_as = "ExternallyTagged<Binary>")]
    #[serde(default)]
    pub binary: Binary = Binary::Present,
    /// Whose supervisor runs it, where its environment decides otherwise: its user's in `local`, and the system's on a machine.
    #[serde_as(deserialize_as = "Option<Word<Scope>>")]
    #[serde(default)]
    pub scope: S,
    /// Each variable it reads, with its value.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub env: BTreeMap<String, String> = BTreeMap::new(),
    /// Folder it runs in.
    pub cwd: Option<String> = None,
    /// User it runs as, under system scope.
    pub user: Option<String> = None,
    /// Resources it may hold.
    #[serde_as(deserialize_as = "Object<Limits>")]
    #[serde(default)]
    pub limits: Limits = Limits { .. },
    /// Daemons it starts after.
    #[serde_as(deserialize_as = "SetPreventDuplicates<_>")]
    #[serde(default)]
    pub after: BTreeSet<Id<{ Kind::Daemon }>> = BTreeSet::new(),
    /// Its output.
    #[serde_as(deserialize_as = "Object<Logs>")]
    #[serde(default)]
    pub logs: Logs = Logs { .. },
    /// How it is kept running.
    #[serde_as(deserialize_as = "Object<K>")]
    #[serde(default)]
    pub keep: K,
    /// Machine of its environment it runs on, where it runs on its environment's own otherwise.
    #[serde(default)]
    pub on: O,
}

/// A daemon's program and its arguments, written as one list whose first item is the program (decision 441).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandLine {
    pub program: Program,
    pub arguments: Vec<String>,
}

/// The program of a daemon's command: a name its host finds, or a path from `/` (decision 383).
#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr)]
pub enum Program {
    /// A name with no `/`.
    Bare(String),
    /// A path from `/`.
    Absolute(String),
}

impl FromStr for Program {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.find('/') {
            Some(0) => Ok(Self::Absolute(s.to_owned())),
            None if !s.is_empty() => Ok(Self::Bare(s.to_owned())),
            Some(_) | None => Err(Refusal::Value { rule: Rule::Program, found: s.to_owned() }),
        }
    }
}

/// A program as written, which each supervisor's file holds.
impl AsRef<str> for Program {
    fn as_ref(&self) -> &str {
        match self {
            Self::Bare(text) | Self::Absolute(text) => text,
        }
    }
}

/// Reads a command line from a list, each item's refusal at its own index.
struct Line;

impl<'de> Visitor<'de> for Line {
    type Value = CommandLine;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str("a program and its arguments, as a list of one item at least") }

    fn visit_seq<A>(self, mut seq: A) -> Result<CommandLine, A::Error>
    where A: SeqAccess<'de> {
        let program = seq.next_element()?.ok_or_else(|| A::Error::invalid_length(0, &self))?;
        Ok(CommandLine { program, arguments: iter::from_fn(|| seq.next_element().transpose()).try_collect()? })
    }
}

impl<'de> Deserialize<'de> for CommandLine {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_seq(Line)
    }
}

/// Where a daemon's program comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum Binary {
    /// Present on its host.
    #[default]
    Present,
    /// A file the engine uploads, by its path.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "file", "module": "zirbana", "positional": ["file"] } }))]
    File(String),
}

/// The one field of the `file` form of a binary.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    file: String,
}

impl<'de> Tagged<'de> for Binary {
    const EXPECTED: &'static str = "`present`, or one key `file` holding a path";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        (word == "present").then_some(Self::Present).ok_or_else(|| E::invalid_value(Unexpected::Str(word), &Self::EXPECTED))
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Upload::deserialize(MapAccessDeserializer::new(map)).map(|Upload { file }| Self::File(file))
    }
}

/// Whose supervisor runs a daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Its user's, as that user.
    User,
    /// The system's.
    System,
}

/// Resources a daemon may hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Memory it may hold.
    pub memory: Option<Size> = None,
    /// Processors it may use.
    pub cpus: Option<NonZero<u16>> = None,
    /// Files it may hold open.
    pub files: Option<NonZero<u32>> = None,
}

/// Output of a daemon, written to a file `tend` rotates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Logs {
    /// Size at which the file rotates: 50 MB unless stated.
    #[serde(rename = "maxSize")]
    pub max_size: Size = Size(NonZero::new(50_000_000).unwrap()),
}
