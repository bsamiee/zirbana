//! Names a writer chooses, and the identity a document gives each thing it declares.

use core::marker::ConstParamTy;

use nutype::nutype;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::{Refusal, Rule};

/// A name a writer chose for one thing of a backend, which becomes a host name of a route, a unit name, and a label.
#[nutype(validate(with = named, error = Refusal), derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, Deserialize))]
pub struct Name(String);

fn named(name: &str) -> Result<(), Refusal> {
    match name.as_bytes() {
        [b'a'..=b'z', rest @ ..] if rest.len() < 63 && rest.last() != Some(&b'-') && rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) => Ok(()),
        [] | [_, ..] => Err(Refusal::Value { rule: Rule::Name, found: name.to_owned() }),
    }
}

/// Kind of a thing a document declares, whose word opens its identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ConstParamTy, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum Kind {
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
