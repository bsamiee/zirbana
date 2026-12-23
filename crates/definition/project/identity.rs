use core::fmt;
use core::marker::ConstParamTy;
use core::str::FromStr;
use std::borrow::Cow;

use itertools::Itertools;
use schemars::transform::Transform;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, IntoDeserializer, MapAccess, Unexpected};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};

use crate::category::Part;
use crate::contract::Role;
use crate::errors::{Refusal, Rule};
use crate::names::{Domain, Key, Name, domain_pattern, name_pattern};
use crate::service::Request;
use crate::wire::Tagged;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ConstParamTy, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
pub enum Kind {
    App,
    Container,
    Daemon,
    Machine,
    Environment,
    Instance,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const LOCAL: &str = "local";

// --- [MODELS] --------------------------------------------------------------------------

macro_rules! field {
    ($type:ty, $field:ident) => {{
        _ = core::mem::offset_of!($type, $field);
        stringify!($field)
    }};
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "Identity of one thing of one kind, written `<kind>:<name>`: the kind is part of the type, so a daemon's identity never \
    stands where a container's is wanted.")]
#[schemars(with = "String", rename = "Id_{KIND}", transform = Role::Kind { word: &KIND.to_string(), part: field!(Self, name) })]
#[schemars(extend("pattern" = format!("^{KIND}:{}{}$", reserved(KIND).into_iter().format_with("", |word, write| write(&format_args!("(?!{word}$)"))), name_pattern())))]
#[display("{KIND}:{name}")]
pub struct Id<const KIND: Kind> {
    name: Name,
}

impl<const KIND: Kind> Id<KIND> {
    #[must_use]
    pub const fn name(&self) -> &Name { &self.name }

    pub fn parse_name(name: &str) -> Result<Self, Refusal> { Name::try_new(name).and_then(Self::try_from) }
}

impl<const KIND: Kind> AsRef<Name> for Id<KIND> {
    fn as_ref(&self) -> &Name { self.name() }
}

impl<const KIND: Kind> core::borrow::Borrow<Name> for Id<KIND> {
    fn borrow(&self) -> &Name { self.name() }
}

impl<const KIND: Kind> TryFrom<Name> for Id<KIND> {
    type Error = Refusal;

    fn try_from(value: Name) -> Result<Self, Self::Error> {
        match reserved(KIND) {
            Some(word) if value.as_ref() == word => Err(Refusal::Value { rule: Rule::Identity(KIND), found: format!("{KIND}:{value}") }),
            Some(_) | None => Ok(Self { name: value }),
        }
    }
}

impl<const KIND: Kind> FromStr for Id<KIND> {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(kind), name)) if kind == KIND => Self::parse_name(name),
            Some((Ok(_) | Err(_), _)) | None => Err(Refusal::Value { rule: Rule::Identity(KIND), found: s.to_owned() }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display)]
#[schemars(description = "Identity of a zone, written `zone:<domain>`, its domain refused as the whole text it was read from.")]
#[schemars(with = "String", extend("pattern" = format!("^zone:{}$", domain_pattern())), transform = Role::Kind { word: "zone", part: field!(Self, domain) })]
#[display("zone:{domain}")]
pub struct ZoneId {
    pub domain: Domain,
}

impl FromStr for ZoneId {
    type Err = Refusal;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        s.strip_prefix("zone:").and_then(|domain| Domain::try_new(domain).ok()).map(|domain| Self { domain }).ok_or_else(|| Refusal::Value { rule: Rule::Zone, found: s.to_owned() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "A process of an app, by the app's identity and the process's name, which the `app` builder attaches to each row it \
    returns.")]
#[serde(deny_unknown_fields)]
#[display("process `{process}` of `{app}`")]
pub struct ProcessReference {
    #[schemars(description = "The app that declares it.")]
    pub app: Id<{ Kind::App }>,
    #[schemars(description = "Its name under that app's `processes`.")]
    pub process: Name,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", field_identifier)]
pub(crate) enum ProcessField {
    App,
    Process,
}

impl ProcessReference {
    #[must_use]
    pub fn hostname(&self) -> impl fmt::Display + '_ { fmt::from_fn(|out| write!(out, "{}.{}", self.app.name(), self.process)) }

    pub fn from_hostname(hostname: &str) -> Result<Self, Refusal> {
        let (app, process) = hostname.split_once('.').ok_or_else(|| Refusal::Value { rule: Rule::ProcessHostname, found: hostname.to_owned() })?;
        Ok(Self { app: Id::parse_name(app)?, process: Name::try_new(process)? })
    }

    pub(crate) fn remaining<'de, A: MapAccess<'de>>(first: &ProcessField, mut map: A) -> Result<Self, A::Error> {
        let duplicate = |field: &ProcessField| match field {
            ProcessField::App => A::Error::duplicate_field(field!(Self, app)),
            ProcessField::Process => A::Error::duplicate_field(field!(Self, process)),
        };
        let (app, process) = match first {
            ProcessField::App => {
                let app = map.next_value()?;
                match map.next_key::<ProcessField>()? {
                    Some(ProcessField::Process) => Ok((app, map.next_value()?)),
                    Some(other) => Err(duplicate(&other)),
                    None => Err(A::Error::missing_field(field!(Self, process))),
                }
            }
            ProcessField::Process => {
                let process = map.next_value()?;
                match map.next_key::<ProcessField>()? {
                    Some(ProcessField::App) => Ok((map.next_value()?, process)),
                    Some(other) => Err(duplicate(&other)),
                    None => Err(A::Error::missing_field(field!(Self, app))),
                }
            }
        }?;
        match map.next_key::<ProcessField>()? {
            Some(other) => Err(duplicate(&other)),
            None => Ok(Self { app, process }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub enum Owner {
    #[display("{}.{key}", app.name)]
    App { app: Id<{ Kind::App }>, key: Key },
    #[display("{name}")]
    Backend { name: Name },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(untagged)]
pub enum Thing {
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("`{_0}`")]
    Container(Id<{ Kind::Container }>),
    #[display("`{_0}`")]
    Daemon(Id<{ Kind::Daemon }>),
    #[display("`{_0}`")]
    Instance(Id<{ Kind::Instance }>),
    #[display("`{_0}`")]
    Part(Part),
}

impl JsonSchema for Thing {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "Thing".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut part = generator.subschema_for::<Part>();
        Role::Uncalled(&Request::schema_name()).transform(&mut part);
        let process = generator.subschema_for::<ProcessReference>();
        let (container, daemon, instance) =
            (generator.subschema_for::<Id<{ Kind::Container }>>(), generator.subschema_for::<Id<{ Kind::Daemon }>>(), generator.subschema_for::<Id<{ Kind::Instance }>>());
        json_schema!({ "anyOf": [process, container, daemon, instance, part] })
    }
}

impl<'de> Tagged<'de> for Thing {
    const EXPECTED: &'static str = "a process, one object of `app` and `process`, the identity of a container, a daemon, or an instance, or a part's word";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match word.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(Kind::Container), name)) => Id::parse_name(name).map(Self::Container).map_err(E::custom),
            Some((Ok(Kind::Daemon), name)) => Id::parse_name(name).map(Self::Daemon).map_err(E::custom),
            Some((Ok(Kind::Instance), name)) => Id::parse_name(name).map(Self::Instance).map_err(E::custom),
            Some((Ok(Kind::App | Kind::Machine | Kind::Environment) | Err(_), _)) => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
            None => Part::deserialize(word.into_deserializer()).map(Self::Part),
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        ProcessReference::deserialize(MapAccessDeserializer::new(map)).map(Self::Process)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn reserved(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::Environment => Some(LOCAL),
        Kind::App => Some("pg"),
        Kind::Container | Kind::Daemon | Kind::Machine | Kind::Instance => None,
    }
}
