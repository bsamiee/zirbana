//! `local`, the environment of this computer: Docker's settings here, and the containers and daemons a writer declares in it.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::Deserialize;

use crate::{Command, Id, Keep, Kind, Lifetime, Refusal, Restart, Size, Start};

/// What runs on this computer, the one implied machine of the environment every backend has.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Local {
    /// Docker of this computer: the size of the Linux guest of a Mac, and when Docker starts.
    pub docker: Option<Docker>,
    /// Containers this computer runs.
    #[serde(default)]
    pub containers: Vec<Container>,
    /// Programs the supervisor of this computer runs directly.
    #[serde(default)]
    pub daemons: Vec<Daemon>,
}

/// Docker of this computer, as a writer departs from the engine's own choices.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Docker {
    /// Processors of the Linux guest of a Mac.
    pub cpus: Option<NonZero<u16>>,
    /// Memory of the Linux guest of a Mac.
    pub memory: Option<Size>,
    /// When Docker starts.
    pub start: Option<Start>,
}

/// A Docker container for any purpose, with a lifetime.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "container", "module": "zirbana", "positional": ["id"] } }))]
pub struct Container {
    /// Identity of this container: `container:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Container }>,
    /// Image it runs.
    pub image: String,
    /// Program and arguments it runs in place of its image's own.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub command: Option<Command>,
    /// Each variable its image reads, with its value.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// When it stops existing.
    pub lifetime: Option<Lifetime>,
    /// How it is kept running.
    pub keep: Option<Keep>,
}

/// A program the supervisor of its host runs directly: launchd on a Mac, systemd on Linux.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "daemon", "module": "zirbana", "positional": ["id"] } }))]
pub struct Daemon {
    /// Identity of this daemon: `daemon:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::Daemon }>,
    /// Program and its arguments.
    #[schemars(with = "Vec<String>", length(min = 1))]
    pub command: Command,
    /// Where its program comes from.
    pub binary: Option<Binary>,
    /// Whose supervisor runs it.
    pub scope: Option<Scope>,
    /// Each variable it reads, with its value.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Folder it runs in.
    pub cwd: Option<String>,
    /// User it runs as, under system scope.
    pub user: Option<String>,
    /// Resources it may hold.
    pub limits: Option<Limits>,
    /// Daemons it starts after.
    #[serde(default)]
    pub after: Vec<Id<{ Kind::Daemon }>>,
    /// Its output.
    pub logs: Option<Logs>,
    /// How it is kept running.
    pub keep: Option<Keep>,
}

/// Where a daemon's program comes from.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Binary {
    /// Present on its host.
    Present,
    /// A file the engine uploads, by its path.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "file", "module": "zirbana", "positional": ["file"] } }))]
    File(String),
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    /// Size at which the file rotates.
    pub max: Option<Size>,
}

/// Each rule across the fields of `local` it breaks: an identity declared twice, an ephemeral container that restarts,
/// a user under a stated user scope, and a daemon after one `local` does not declare.
pub(crate) fn broken(local: &Local) -> impl Iterator<Item = Refusal> {
    fn repeated<'local, const KIND: Kind>(ids: impl Iterator<Item = &'local Id<KIND>>) -> impl Iterator<Item = Refusal> {
        ids.fold(BTreeMap::<_, usize>::new(), |mut counts, id| {
            *counts.entry(id).or_default() += 1;
            counts
        })
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(id, _)| Refusal::Repeated { kind: KIND, name: id.name.clone() })
    }
    let declared = local.daemons.iter().map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
    let restarts = local.containers.iter().filter_map(|container| match (&container.lifetime, container.keep.as_ref().and_then(|keep| keep.restart)) {
        (Some(Lifetime::Ephemeral), Some(restart @ (Restart::OnFailure | Restart::Always))) => Some(Refusal::Restarts { container: container.id.clone(), restart }),
        (Some(Lifetime::Ephemeral), Some(Restart::Never) | None)
        | (Some(Lifetime::Expiring { time: _, renew: _ } | Lifetime::Stable) | None, Some(Restart::Never | Restart::OnFailure | Restart::Always) | None) => None,
    });
    let users = local.daemons.iter().filter_map(|daemon| match (daemon.scope, &daemon.user) {
        (Some(Scope::User), Some(user)) => Some(Refusal::User { daemon: daemon.id.clone(), user: user.clone() }),
        (Some(Scope::User), None) | (Some(Scope::System) | None, Some(_) | None) => None,
    });
    let undeclared = local
        .daemons
        .iter()
        .flat_map(|daemon| daemon.after.iter().map(move |after| (daemon, after)))
        .filter(move |(_, after)| !declared.contains(after))
        .map(|(daemon, after)| Refusal::Undeclared { daemon: daemon.id.clone(), after: after.clone() });
    repeated(local.containers.iter().map(|container| &container.id)).chain(repeated(local.daemons.iter().map(|daemon| &daemon.id))).chain(restarts).chain(users).chain(undeclared)
}
