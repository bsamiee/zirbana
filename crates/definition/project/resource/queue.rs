use core::fmt;
use std::borrow::Cow;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{Error, IgnoredAny, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::json;
use serde_with::DeserializeAs;

use crate::decoding::{ExternallyTagged, Tagged};
use crate::errors::InvalidValue;
use crate::names::{Key, Name};
use crate::quantities::Duration;
use crate::resource::{RETENTION, RequestTag, database_reference, is_default_retention};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Queue {
    Private { retention: Duration, database: Option<Key> },
    Named { queue: Named, from: Option<Key> },
}

impl Default for Queue {
    fn default() -> Self { Self::Private { retention: RETENTION, database: None } }
}

impl JsonSchema for Queue {
    fn schema_name() -> Cow<'static, str> { stringify!(Queue).into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema { Stated::<Name, Key>::json_schema(generator) }
}

impl Serialize for Queue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let fields = match self {
            Self::Private { retention, database } => Stated { name: None, retention: Some(*retention).filter(|duration| !is_default_retention(duration)), database: database.as_ref(), from: None },
            Self::Named { queue, from } => queue.fields(from.as_ref()),
        };
        fields.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Queue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let Stated { name, retention, database, from } = Stated::<Name, Key>::deserialize(deserializer)?;
        match (name, retention, database, from) {
            (None, None, None, None) => Err(D::Error::custom(InvalidValue::new("a queue with a `name`, a `retention`, a private `database`, or a named sender's `from`", "{}"))),
            (Some(name), _, Some(_), _) => Err(D::Error::custom(homed_elsewhere(&name))),
            (Some(name), retention, None, from) => Ok(Self::Named { queue: Named { name, retention: retention.unwrap_or(RETENTION) }, from }),
            (None, retention, database, None) => Ok(Self::Private { retention: retention.unwrap_or(RETENTION), database }),
            (None, _, _, Some(_)) => Err(D::Error::missing_field("name")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Role {
    Private,
    Sender,
    Receiver,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A named queue an app receives, as the backend's queue value prints it, and the PostgreSQL request of its own its work \
    commits in.")]
#[serde(deny_unknown_fields)]
pub struct Receive {
    #[schemars(description = "The queue, as `needs` prints its value.")]
    pub queue: Named,
    #[schemars(description = "The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that \
        request's value and prints as its key.")]
    #[schemars(transform = database_reference())]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<Key> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub name: Name,
    pub retention: Duration,
}

impl Named {
    #[must_use]
    pub const fn new(name: Name) -> Self { Self { name, retention: RETENTION } }

    fn fields<'queue>(&'queue self, from: Option<&'queue Key>) -> Stated<&'queue Name, &'queue Key> {
        Stated { name: Some(&self.name), retention: Some(self.retention).filter(|duration| !is_default_retention(duration)), database: None, from }
    }
}

impl JsonSchema for Named {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "Named".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut queue = generator.subschema_for::<Queue>();
        queue.insert("required".to_owned(), json!(["name"]));
        json_schema!({ "type": "object", "properties": { "queue": queue }, "required": ["queue"], "additionalProperties": false })
    }
}

impl<'de> Tagged<'de> for Named {
    const EXPECTED: &'static str = "a named queue, one key `queue` holding its `name`";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match map.next_key::<RequestTag>()? {
            Some(RequestTag::Queue) => {
                let Stated { name, retention, database, from: _ } = map.next_value::<Stated<Name, IgnoredAny>>()?;
                match (name, database) {
                    (Some(name), None) => Ok(Self { name, retention: retention.unwrap_or(RETENTION) }),
                    (Some(name), Some(_)) => Err(A::Error::custom(homed_elsewhere(&name))),
                    (None, _) => Err(A::Error::missing_field("name")),
                }
            }
            None => Err(A::Error::invalid_length(0, &Self::EXPECTED)),
            Some(_) => Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

impl<'de> Deserialize<'de> for Named {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl Serialize for Named {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        serializer.collect_map([(RequestTag::Queue.into_str(), self.fields(None))])
    }
}

#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields, bound(deserialize = "N: Deserialize<'de>, K: Deserialize<'de>"))]
#[schemars(rename = "Queue", bound = "", extend("minProperties" = 1, "not" = { "required": ["name", "database"] }, "dependentRequired" = { "from": ["name"] }))]
#[schemars(description = "A queue an app requests by its name, its retention, its database, or more, each stated with a value: the backend's where \
    it states a name, and its app's alone otherwise.")]
struct Stated<N, K> {
    #[schemars(description = "Name of the queue, under which the backend owns it.", with = "Name")]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    name: Option<N>,
    #[schemars(description = "How long finished and dead work is kept: 7 days unless stated.", with = "Duration")]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    retention: Option<Duration>,
    #[schemars(description = "The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that \
        request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own.")]
    #[schemars(with = "Key", transform = database_reference())]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    database: Option<K>,
    #[schemars(
        description = "The sender app's own PostgreSQL request, as its value or key. Required when the app has more than one PostgreSQL request. A receiver chooses its database independently."
    )]
    #[schemars(with = "Key", transform = database_reference())]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    from: Option<K>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn homed_elsewhere(name: &Name) -> impl fmt::Display { fmt::from_fn(move |out| write!(out, "the queue `{name}` takes its `database` from the app receiving it")) }
