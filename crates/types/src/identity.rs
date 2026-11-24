//! Names a writer chooses, and the identity a document gives each thing it declares.

use core::marker::ConstParamTy;
use std::collections::BTreeSet;

use nutype::nutype;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::{Refusal, Rule};

/// A name a writer chose for one thing of a backend, which becomes a host name of a route, a unit name, and a label.
#[nutype(validate(with = named, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr, Deserialize))]
pub struct Name(String);

fn named(name: &str) -> Result<(), Refusal> {
    match name.as_bytes() {
        [b'a'..=b'z', rest @ ..] if rest.len() < 63 && rest.last() != Some(&b'-') && rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Name, found: name.to_owned() }),
    }
}

/// A key an app chose for a need or a setting: a letter, then letters and digits, of any length, since it becomes a variable name and a field of the accessor.
#[nutype(validate(with = keyed, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr))]
pub struct Key(String);

fn keyed(key: &str) -> Result<(), Refusal> {
    match key.as_bytes() {
        [first, rest @ ..] if first.is_ascii_alphabetic() && rest.iter().all(u8::is_ascii_alphanumeric) => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Key, found: key.to_owned() }),
    }
}

/// Kind of a thing a document declares, whose word opens its identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ConstParamTy, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum Kind {
    App,
    Container,
    Daemon,
}

/// Identity of one thing of one kind, written `<kind>:<name>`: the kind is part of the type, so a daemon's identity never stands where a container's is wanted.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
#[serde(try_from = "String")]
#[schemars(with = "String", rename = "Id_{KIND}", extend("x-zirbana" = { "kind": KIND.to_string() }))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    pub name: Name,
}

impl<const KIND: Kind> TryFrom<String> for Id<KIND> {
    type Error = Refusal;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(kind), name)) if kind == KIND => Name::try_new(name).map(|name| Self { name }),
            Some((Ok(_) | Err(_), _)) | None => Err(Refusal::Value { rule: Rule::Identity(KIND), found: value }),
        }
    }
}

/// Identity of a request: an unnamed one is its app's alone under `<app>.<key>`, and a named one belongs to the backend under its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Owner {
    #[display("{}.{key}", app.name)]
    App { app: Id<{ Kind::App }>, key: Key },
    #[display("{name}")]
    Backend { name: Name },
}

/// Each identity of one kind declared more than once, once.
pub(crate) fn repeated<'id, const KIND: Kind>(ids: impl Iterator<Item = &'id Id<KIND>>) -> impl Iterator<Item = Refusal> {
    let mut seen = BTreeSet::new();
    ids.filter(|id| !seen.insert(*id)).collect::<BTreeSet<_>>().into_iter().map(|id| Refusal::Repeated { kind: KIND, name: id.name.clone() })
}
