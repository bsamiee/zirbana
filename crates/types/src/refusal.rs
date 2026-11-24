//! What a document breaks: a refusal per rule, each naming its subject, and the one error of decoding a document.

use core::fmt;
use std::collections::BTreeSet;

use jiff::SpanFieldwise;
use nonempty_collections::NEVec;

use crate::{Id, Key, Kind, Name, Owner, Restart};

/// Release of the engine, the one schema it reads.
pub(crate) const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// A rule a document breaks, with the subject it names.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// A value written as text that does not follow its rule, as written.
    #[error("`{found}` is not {rule}")]
    Value { rule: Rule, found: String },
    #[error("`{:#}` is not a span of time above zero", found.0)]
    Duration { found: SpanFieldwise },
    /// Two things of one kind declared with one identity.
    #[error("`{kind}:{name}` is declared more than once")]
    Repeated { kind: Kind, name: Name },
    /// An ephemeral container that restarts, where removal at its stop and a restart exclude each other.
    #[error("`{container}` is ephemeral and restarts `{restart}`, where an ephemeral container restarts `never`")]
    Restarts { container: Id<{ Kind::Container }>, restart: Restart },
    /// A daemon that starts after one its environment does not declare.
    #[error("`{daemon}` starts after `{after}`, which `local` does not declare")]
    Undeclared { daemon: Id<{ Kind::Daemon }>, after: Id<{ Kind::Daemon }> },
    /// A daemon that starts after itself through `after`, an order no supervisor can keep.
    #[error("`{daemon}` starts after itself, through `after`")]
    Cycle { daemon: Id<{ Kind::Daemon }> },
    /// Keys of one app that yield one variable, each of which a process reads under that one name.
    #[error("`{app}` yields `{variable}` from each of its keys {}", fmt::from_fn(|formatter| {
        keys.iter().enumerate().try_for_each(|(index, key)| write!(formatter, "{}`{key}`", if index == 0 { "" } else { ", " }))
    }))]
    Variable { app: Id<{ Kind::App }>, variable: String, keys: BTreeSet<Key> },
    /// A variable of an app's build that names no plain setting of that app.
    #[error("`{app}` passes `{setting}` to its build as `{variable}`, {reason}")]
    Env { app: Id<{ Kind::App }>, variable: String, setting: Key, reason: Unbaked },
    /// A key an app states under both `needs` and `settings`, where one field of its accessor holds one of them.
    #[error("`{app}` states `{key}` under both `needs` and `settings`, where one field of its accessor holds one")]
    Both { app: Id<{ Kind::App }>, key: Key },
    /// A kept thing whose field, as stated or by default, holds a value its supervisor cannot honor.
    #[error("`{kind}:{name}` holds a `{field}` that {supervisor} cannot honor")]
    Unhonored { kind: Kind, name: Name, field: Field, supervisor: Supervisor },
    /// An extension a database requests that its PostgreSQL cannot install.
    #[error("`{owner}` requests `{extension}`, which PostgreSQL cannot install")]
    Extension { owner: Owner, extension: String },
    /// A share whose name runs past the limit of the member that holds it.
    #[error("`{owner}` names a share past {limit} characters, the limit of its member")]
    Share { owner: Owner, limit: usize },
}

/// Why a document is refused: its text does not fit the shape, or it breaks rules across its fields.
#[derive(Debug, thiserror::Error)]
pub enum DocumentError {
    /// The first field the shape refuses, by its path, or the root for a missing key and for input after the document.
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    /// Every rule across fields the decoded document breaks.
    #[error("{}", fmt::from_fn(|formatter| {
        let (first, rest) = _0.split_first();
        write!(formatter, "{first}")?;
        rest.iter().try_for_each(|refusal| write!(formatter, "\n{refusal}"))
    }))]
    Rules(NEVec<Refusal>),
}

/// What a value written as text must be, in the words its refusal prints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Rule {
    #[display("a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, 63 characters at most")]
    Name,
    #[display("the schema of this engine, `{ENGINE}`")]
    Schema,
    #[display("the identity of a {_0}: `{_0}:` and a name")]
    Identity(Kind),
    #[display("where an HTTP probe asks: a path from `/`, with an optional `:<port>` before it")]
    Http,
    #[display("a size above zero: a count of bytes, or a number and an SI or IEC unit")]
    Size,
    #[display("a key: a letter, then letters and digits")]
    Key,
    #[display("an image by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits")]
    Reference,
}

/// Why a build cannot bake a setting into its output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Unbaked {
    #[display("which its app does not state")]
    Unset,
    #[display("which is a secret, and what a build bakes in is public")]
    Secret,
}

/// A field of a container or a daemon that a supervisor can refuse, by its path in the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Field {
    #[display("keep.start")]
    Start,
    #[display("keep.attempts")]
    Attempts,
    #[display("keep.ready")]
    Ready,
    #[display("keep.stop.signal")]
    Signal,
    #[display("limits.memory")]
    Memory,
    #[display("limits.cpus")]
    Cpus,
    #[display("after")]
    After,
    #[display("user")]
    User,
}

/// What keeps a container or a daemon running: Docker's daemon, or the supervisor of its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Supervisor {
    Docker,
    #[display("launchd")]
    Launchd,
    #[display("systemd")]
    Systemd,
}
