//! `local`, the environment of this computer: Docker's settings here, and the containers and daemons a writer declares in it.

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess, Unexpected};
use serde_with::{MapPreventDuplicates, serde_as};
use zirbana_types::{By, Command, Field, Formed, Forms, Id, Keep, Kind, Lifetime, Object, Refusal, Restart, Size, Subject, Word};

use crate::document::repeated;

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
}

/// A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.
#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "K: Deserialize<'de> + Default"))]
#[schemars(rename = "Daemon", bound = "K: JsonSchema + Default")]
#[schemars(extend("x-zirbana" = { "builder": { "name": "daemon", "module": "zirbana", "positional": ["id"] } }))]
pub struct Daemon<K = Keep> {
    /// Identity of this daemon: `daemon:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Daemon }>,
    /// Program and its arguments.
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: Command,
    /// Where its program comes from.
    #[serde_as(deserialize_as = "Formed<Binary>")]
    #[serde(default)]
    pub binary: Binary,
    /// Whose supervisor runs it.
    #[serde_as(deserialize_as = "Word<Scope>")]
    #[serde(default)]
    pub scope: Scope,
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

impl<'de> Forms<'de> for Binary {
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
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// Its user's, as that user.
    #[default]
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

/// Each rule across the fields of `local` it breaks: an identity declared twice, an ephemeral container that restarts, a daemon after one `local`
/// does not declare, and a daemon after itself through `after`. A user under user scope is the resolver's to refuse, since its refusal names the
/// supervisor.
pub(crate) fn broken(local: &Local) -> impl Iterator<Item = Refusal> {
    let restarts = local.containers.iter().filter_map(|container| match (container.lifetime, container.keep.restart) {
        (Lifetime::Ephemeral, Some(restart @ (Restart::OnFailure | Restart::Always))) =>
            Some(Refusal::Unhonored { subject: Subject::Thing { kind: Kind::Container, name: container.id.name.clone() }, field: Field::Restart(restart), by: By::Ephemeral }),
        (Lifetime::Ephemeral, Some(Restart::Never) | None) | (Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable, Some(Restart::Never | Restart::OnFailure | Restart::Always) | None) => None,
    });
    let after = local.daemons.iter().fold(BTreeMap::<_, BTreeSet<_>>::new(), |mut after, daemon| {
        after.entry(&daemon.id).or_default().extend(&daemon.after);
        after
    });
    // Every daemon each one starts after, directly or through others, grown until a step adds none.
    let reached = |daemon| {
        iter::successors(after.get(daemon).cloned(), |reached: &BTreeSet<_>| {
            let next = reached.iter().filter_map(|id| after.get(id)).flatten().chain(reached).copied().collect::<BTreeSet<_>>();
            (next.len() > reached.len()).then_some(next)
        })
        .last()
    };
    let undeclared = after.iter().flat_map(|(daemon, ids)| {
        ids.iter().filter(|id| !after.contains_key(*id)).map(|id| Refusal::Unresolved {
            subject: Subject::Thing { kind: Kind::Daemon, name: daemon.name.clone() },
            names: Subject::Thing { kind: Kind::Daemon, name: id.name.clone() },
            within: Box::new(Subject::Local),
        })
    });
    let cycles = after.keys().filter(|daemon| reached(**daemon).is_some_and(|reached| reached.contains(**daemon))).map(|daemon| Refusal::Cycle { daemon: (*daemon).clone() });
    let rules = undeclared.chain(cycles).collect::<Vec<_>>();
    let containers = repeated(local.containers.iter().map(|container| &container.id), Subject::Local);
    containers.chain(repeated(local.daemons.iter().map(|daemon| &daemon.id), Subject::Local)).chain(restarts).chain(rules)
}
