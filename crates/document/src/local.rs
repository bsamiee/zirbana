//! `local`, the environment of this computer: Docker's settings here, and the containers and daemons a writer declares in it.

use core::num::NonZero;
use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess, Unexpected};
use serde_with::{MapPreventDuplicates, serde_as};
use zirbana_types::{Command, ExternallyTagged, Id, Keep, Kind, Lifetime, Object, Size, Tagged, Word};

/// What runs on this computer, the one implied machine of the environment every backend has.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Local {
    /// Docker of this computer: the size of the Linux guest of a Mac, and when Docker starts.
    #[serde_as(deserialize_as = "Object<Docker>")]
    #[serde(default)]
    pub docker: Docker,
    /// Containers this computer runs.
    #[serde_as(deserialize_as = "Vec<Object<Container>>")]
    #[serde(default)]
    pub containers: Vec<Container>,
    /// Programs the supervisor of this computer runs directly.
    #[serde_as(deserialize_as = "Vec<Object<Daemon>>")]
    #[serde(default)]
    pub daemons: Vec<Daemon>,
}

/// Docker of this computer, as a writer departs from the engine's own choices.
#[serde_as]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Docker {
    /// Processors of the Linux guest of a Mac.
    pub cpus: Option<NonZero<u16>>,
    /// Memory of the Linux guest of a Mac.
    pub memory: Option<Size>,
    /// When Docker starts, where the engine starts it on first use otherwise.
    #[serde_as(deserialize_as = "Option<Word<DockerStart>>")]
    pub start: Option<DockerStart>,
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
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default"))]
#[schemars(rename = "Container", bound = "K: JsonSchema + Default")]
#[schemars(extend("x-zirbana" = { "builder": { "name": "container", "module": "zirbana", "positional": ["id"] } }))]
pub struct Container<K = Keep> {
    /// Identity of this container: `container:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Container }>,
    /// Image it runs.
    pub image: String,
    /// Arguments that replace its image's command, run through its image's entrypoint.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub command: Option<Command>,
    /// Each variable its image reads, with its value.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// When it stops existing.
    #[serde(default)]
    pub lifetime: Lifetime,
    /// How it is kept running.
    #[serde_as(deserialize_as = "Object<K>")]
    #[serde(default)]
    pub keep: K,
    /// Port it listens on, which a route to it and a `ready` probe naming no port reach (decision 196).
    pub port: Option<NonZero<u16>>,
    /// Machine of its environment it runs on, where it runs on its environment's own otherwise (decision 154).
    pub on: Option<Id<{ Kind::Machine }>>,
}

/// A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.
// `K` and `S` are its `keep` and its scope as a stage holds them: as stated, or as the resolver decides them (decision 386).
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default, S: Default, Option<Word<Scope>>: serde_with::DeserializeAs<'de, S>"))]
#[schemars(rename = "Daemon", bound = "K: JsonSchema + Default, S: JsonSchema + Default")]
#[schemars(extend("x-zirbana" = { "builder": { "name": "daemon", "module": "zirbana", "positional": ["id"] } }))]
pub struct Daemon<K = Keep, S = Option<Scope>> {
    /// Identity of this daemon: `daemon:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Daemon }>,
    /// Program and its arguments.
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: Command,
    /// Where its program comes from.
    #[serde_as(deserialize_as = "ExternallyTagged<Binary>")]
    #[serde(default)]
    pub binary: Binary,
    /// Whose supervisor runs it, where its environment decides otherwise: its user's in `local`, and the system's on a machine (section 08.3).
    #[serde_as(deserialize_as = "Option<Word<Scope>>")]
    #[serde(default)]
    pub scope: S,
    /// Each variable it reads, with its value.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Folder it runs in.
    pub cwd: Option<String>,
    /// User it runs as, under system scope.
    pub user: Option<String>,
    /// Resources it may hold.
    #[serde_as(deserialize_as = "Object<Limits>")]
    #[serde(default)]
    pub limits: Limits,
    /// Daemons it starts after.
    #[serde(default)]
    pub after: Vec<Id<{ Kind::Daemon }>>,
    /// Its output.
    #[serde_as(deserialize_as = "Object<Logs>")]
    #[serde(default)]
    pub logs: Logs,
    /// How it is kept running.
    #[serde_as(deserialize_as = "Object<K>")]
    #[serde(default)]
    pub keep: K,
    /// Machine of its environment it runs on, where it runs on its environment's own otherwise (decision 154).
    pub on: Option<Id<{ Kind::Machine }>>,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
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
    pub memory: Option<Size>,
    /// Processors it may use.
    pub cpus: Option<NonZero<u16>>,
    /// Files it may hold open.
    pub files: Option<NonZero<u32>>,
}

/// Output of a daemon, written to a file `tend` rotates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Logs {
    /// Size at which the file rotates: 50 MB unless stated.
    pub max: Size = Size(NonZero::new(50_000_000).unwrap()),
}
