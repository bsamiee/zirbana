//! What a document breaks: a refusal per rule, each naming its subject, and the one error of decoding a document.

use core::fmt;

use bytesize::ByteSize;
use jiff::SpanFieldwise;
use nonempty_collections::NEVec;

use crate::{Id, Kind, Name, Restart};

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
    #[error("`{found}` is not a size above zero")]
    Size { found: ByteSize },
    /// Two things of one kind declared with one identity.
    #[error("`{kind}:{name}` is declared more than once")]
    Repeated { kind: Kind, name: Name },
    /// An ephemeral container that restarts, where removal at its stop and a restart exclude each other.
    #[error("`{container}` is ephemeral and restarts `{restart}`, where an ephemeral container restarts `never`")]
    Restarts { container: Id<{ Kind::Container }>, restart: Restart },
    /// A daemon that runs as another user under user scope, which runs it as its own.
    #[error("`{daemon}` runs as `{user}` under user scope, which runs it as its own user")]
    User { daemon: Id<{ Kind::Daemon }>, user: String },
    /// A daemon that starts after one its environment does not declare.
    #[error("`{daemon}` starts after `{after}`, which `local` does not declare")]
    Undeclared { daemon: Id<{ Kind::Daemon }>, after: Id<{ Kind::Daemon }> },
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
}
