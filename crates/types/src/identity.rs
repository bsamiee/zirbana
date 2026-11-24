//! Names a writer chooses, and the identity a document gives each thing it declares.

use core::marker::ConstParamTy;
use core::str::FromStr;

use nutype::nutype;
use schemars::JsonSchema;
use serde_with::DeserializeFromStr;

use crate::{Refusal, Rule};

/// A name a writer chose for one thing of a backend, which becomes a host name of a route, a unit name, and a label.
///
/// A refused name decodes to its refusal alone, through its `FromStr`, where nutype's own decode appends the type's name.
#[nutype(validate(with = named, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Name(String);

fn named(name: &str) -> Result<(), Refusal> {
    match name.as_bytes() {
        [b'a'..=b'z', rest @ ..] if labelled(rest) => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Name, found: name.to_owned() }),
    }
}

/// Whether the characters of a label after its first are lowercase letters, digits, and inner hyphens, 63 characters at most with the first.
fn labelled(rest: &[u8]) -> bool { rest.len() < 63 && rest.last() != Some(&b'-') && rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) }

/// A key an app chose for a need or a setting: a letter, then letters and digits, of any length, since it becomes a variable name and a field of the accessor.
#[nutype(validate(with = keyed, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Key(String);

fn keyed(key: &str) -> Result<(), Refusal> {
    match key.as_bytes() {
        [first, rest @ ..] if first.is_ascii_alphabetic() && rest.iter().all(u8::is_ascii_alphanumeric) => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Key, found: key.to_owned() }),
    }
}

/// Kind of a thing a document declares, whose word opens its identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ConstParamTy, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum Kind {
    App,
    Container,
    Daemon,
    Machine,
    Environment,
}

/// Identity of one thing of one kind, written `<kind>:<name>`: the kind is part of the type, so a daemon's identity never stands where a container's is wanted.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(with = "String", rename = "Id_{KIND}", extend("x-zirbana" = { "kind": KIND.to_string() }))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    pub name: Name,
}

impl<const KIND: Kind> FromStr for Id<KIND> {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(kind), name)) if kind == KIND => Name::try_new(name).map(|name| Self { name }),
            Some((Ok(_) | Err(_), _)) | None => Err(Refusal::Value { rule: Rule::Identity(KIND), found: s.to_owned() }),
        }
    }
}

/// Identity of a zone, written `zone:<domain>`.
///
/// A domain is labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most,
/// and 253 in all, where a name opens with a letter and holds no `.` (decision 142).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, DeserializeFromStr, JsonSchema, derive_more::Display)]
#[schemars(with = "String", extend("x-zirbana" = { "kind": "zone" }))]
#[display("zone:{domain}")]
pub struct ZoneId {
    domain: String,
}

impl FromStr for ZoneId {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.strip_prefix("zone:") {
            Some(domain) if domain.len() <= 253 && domain.split('.').all(|label| matches!(label.as_bytes(), [b'a'..=b'z' | b'0'..=b'9', rest @ ..] if labelled(rest))) =>
                Ok(Self { domain: domain.to_owned() }),
            Some(_) | None => Err(Refusal::Value { rule: Rule::Zone, found: s.to_owned() }),
        }
    }
}

/// Identity of a key an app states, under `needs` or `settings`, written `<app>.<key>`, or of a queue the backend owns, under its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Owner {
    #[display("{}.{key}", app.name)]
    App { app: Id<{ Kind::App }>, key: Key },
    #[display("{name}")]
    Backend { name: Name },
}
