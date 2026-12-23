use core::num::NonZero;
use std::borrow::Cow;

use nutype::nutype;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{Error, IgnoredAny, IntoDeserializer, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use serde_with::{DeserializeAs, DeserializeFromStr, SerializeDisplay};
use url::{Host, Url};

use crate::catalog::postgres::Postgres;
use crate::category::Category;
use crate::contract::Role;
use crate::definition::{described, unhonored};
use crate::errors::{By, Field, Refusal, Rule, Subject};
use crate::identity::{Owner, ProcessField, ProcessReference};
use crate::measure::{Days, Duration};
use crate::names::{Key, Name};
use crate::process::{HttpPath, optional_route_path};
use crate::wire::{ExternallyTagged, Tagged};

// --- [CONSTANTS] -----------------------------------------------------------------------

const RETENTION: Duration = Duration::from_secs(NonZero::new(7 * 86_400).unwrap());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum QueueRole {
    Private,
    Sender,
    Receiver,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sharing<'request> {
    Queue(Duration),
    Bucket(&'request Objects),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RequestField {
    Process(ProcessField),
    Tag(RequestTag),
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema, strum::EnumDiscriminants)]
#[schemars(description = "A service share or process reference. An unnamed share is private to its app. A named bucket or queue belongs to the backend.")]
#[schemars(rename_all = "lowercase", transform = worded)]
#[strum_discriminants(name(RequestTag), vis(pub(crate)), derive(Deserialize, strum::IntoStaticStr))]
#[strum_discriminants(serde(rename_all = "lowercase", variant_identifier), strum(serialize_all = "lowercase", const_into_str))]
pub enum Request {
    #[schemars(description = "A PostgreSQL database.")]
    #[schemars(transform = Role::Builder { name: "postgres", module: "zirbana", positional: vec![] })]
    Postgres(Postgres),
    #[schemars(description = "A bucket of object storage, with how its objects are served and kept, which the backend owns where it states a name \
        and every app that passes it shares, and its app alone holds otherwise.")]
    #[schemars(transform = Role::Builder { name: "bucket", module: "zirbana", positional: vec!["name"] })]
    Bucket(Objects),
    #[schemars(description = "Key prefix on the server every app's cache shares, its keys evicted at any time, and pub/sub on its channels.")]
    #[schemars(transform = Role::Builder { name: "cache", module: "zirbana", positional: vec![] })]
    Cache,
    #[schemars(description = "Key-value data kept until its time passes or a client deletes it, never evicted, sessions and locks among it.")]
    #[schemars(transform = Role::Builder { name: "kv", module: "zirbana", positional: vec![] })]
    Kv,
    #[schemars(description = "A stream, with how long it keeps an entry no group read.")]
    #[schemars(transform = Role::Builder { name: "stream", module: "zirbana", positional: vec![] })]
    Stream(Stream),
    #[schemars(description = "A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone \
        holds and receives otherwise.")]
    #[schemars(transform = Role::Builder { name: "queue", module: "zirbana", positional: vec!["name"] })]
    Queue(Queue),
    #[schemars(description = "A queue the backend owns, which this app alone receives and works, every other app naming it sending to it.")]
    #[schemars(transform = Role::Builder { name: "receive", module: "zirbana", positional: vec!["queue"] })]
    Receive(Receive),
    #[schemars(description = "The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a \
        sign-in client where it states one.")]
    #[schemars(transform = Role::Builder { name: "identity", module: "zirbana", positional: vec![] })]
    Identity(Identity),
    #[schemars(untagged)]
    Process(ProcessReference),
}

impl Request {
    #[must_use]
    pub const fn queue_role(&self) -> Option<QueueRole> {
        match self {
            Self::Queue(Queue::Private { .. }) => Some(QueueRole::Private),
            Self::Queue(Queue::Named { .. }) => Some(QueueRole::Sender),
            Self::Receive(_) => Some(QueueRole::Receiver),
            _ => None,
        }
    }

    pub(crate) const fn sharing(&self) -> Option<(&Name, Sharing<'_>)> {
        match self {
            Self::Queue(Queue::Named { queue: Named { name, retention }, .. }) | Self::Receive(Receive { queue: Named { name, retention }, .. }) => Some((name, Sharing::Queue(*retention))),
            Self::Bucket(options @ Objects { name: Some(name), .. }) => Some((name, Sharing::Bucket(options))),
            Self::Queue(Queue::Private { .. }) | Self::Bucket(Objects { name: None, .. }) | Self::Postgres(_) | Self::Cache | Self::Kv | Self::Stream(_) | Self::Identity(_) | Self::Process(_) => None,
        }
    }
}

impl<'de> Tagged<'de> for Request {
    const EXPECTED: &'static str = "a process reference or a resource request";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match RequestTag::deserialize(word.into_deserializer())? {
            RequestTag::Cache => Ok(Self::Cache),
            RequestTag::Kv => Ok(Self::Kv),
            RequestTag::Queue => Ok(Self::Queue(Queue::default())),
            RequestTag::Postgres | RequestTag::Bucket | RequestTag::Stream | RequestTag::Receive | RequestTag::Identity | RequestTag::Process =>
                Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED)),
        }
    }

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match map.next_key::<RequestField>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))? {
            RequestField::Process(field) => ProcessReference::remaining(&field, map).map(Self::Process),
            RequestField::Tag(RequestTag::Postgres) => map.next_value().map(Self::Postgres),
            RequestField::Tag(RequestTag::Queue) => map.next_value().map(Self::Queue),
            RequestField::Tag(RequestTag::Bucket) => map.next_value().map(Self::Bucket),
            RequestField::Tag(RequestTag::Stream) => map.next_value().map(Self::Stream),
            RequestField::Tag(RequestTag::Receive) => map.next_value().map(Self::Receive),
            RequestField::Tag(RequestTag::Identity) => map.next_value().map(Self::Identity),
            RequestField::Tag(RequestTag::Cache | RequestTag::Kv | RequestTag::Process) => Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { ExternallyTagged::<Self>::deserialize_as(deserializer) }
}

impl Serialize for Request {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        let tag: &'static str = RequestTag::from(self).into();
        match self {
            Self::Cache | Self::Kv => tag.serialize(serializer),
            Self::Queue(queue) if *queue == Queue::default() => tag.serialize(serializer),
            Self::Queue(fields) => serializer.collect_map([(tag, fields)]),
            Self::Postgres(fields) => serializer.collect_map([(tag, fields)]),
            Self::Bucket(fields) => serializer.collect_map([(tag, fields)]),
            Self::Stream(fields) => serializer.collect_map([(tag, fields)]),
            Self::Receive(fields) => serializer.collect_map([(tag, fields)]),
            Self::Identity(fields) => serializer.collect_map([(tag, fields)]),
            Self::Process(reference) => reference.serialize(serializer),
        }
    }
}

impl From<&Request> for Category {
    fn from(value: &Request) -> Self {
        match value {
            Request::Postgres(_) => Self::RelationalDatabase,
            Request::Bucket(_) => Self::ObjectStorage,
            Request::Cache => Self::Cache,
            Request::Kv => Self::KeyValue,
            Request::Stream(_) => Self::Stream,
            Request::Queue(_) | Request::Receive(_) => Self::Queue,
            Request::Identity(_) => Self::Identity,
            Request::Process(_) => Self::Process,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A bucket an app requests by its name, or by how its objects are served and kept, each option set with the engine's admin \
    key and held by every form of object storage.")]
#[serde(default, deny_unknown_fields)]
pub struct Objects {
    #[schemars(description = "Name of the bucket, under which the backend owns it.")]
    #[schemars(with = "Name")]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub name: Option<Name> = None,
    #[schemars(description = "Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub public: bool = false,
    #[schemars(description = "Time in whole days after which an object expires: never unless stated.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expire: Option<Days> = None,
    #[schemars(description = "Whether no app key deletes, hides, or replaces what a key shows, from its first write until `expire` removes it: \
        `false` unless stated.")]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub lock: bool = false,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A stream with separate retained history and an optional transactional publishing database.")]
#[serde(default, deny_unknown_fields)]
pub struct Stream {
    #[schemars(description = "How long an entry no group read is kept: 7 days unless stated.")]
    #[serde(skip_serializing_if = "retained")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "The app's PostgreSQL request that publishes through its outbox. The sole PostgreSQL request is used when omitted.")]
    #[schemars(with = "Key", transform = database_reference())]
    #[serde(default, deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize", skip_serializing_if = "Option::is_none")]
    pub from: Option<Key> = None,
}

pub(crate) const fn database_reference() -> Role<'static> {
    _ = core::mem::offset_of!(crate::application::App, needs);
    Role::Key { field: stringify!(needs), tag: Some(RequestTag::Postgres.into_str()) }
}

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
            Self::Private { retention, database } => Stated { name: None, retention: Some(*retention).filter(|duration| !retained(duration)), database: database.as_ref(), from: None },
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
            (None, None, None, None) => Err(D::Error::custom(Refusal::Value { rule: Rule::Queue, found: "{}".into() })),
            (Some(name), _, Some(_), _) => Err(D::Error::custom(homed_elsewhere(name))),
            (Some(name), retention, None, from) => Ok(Self::Named { queue: Named { name, retention: retention.unwrap_or(RETENTION) }, from }),
            (None, retention, database, None) => Ok(Self::Private { retention: retention.unwrap_or(RETENTION), database }),
            (None, _, _, Some(_)) => Err(D::Error::missing_field("name")),
        }
    }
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
        Stated { name: Some(&self.name), retention: Some(self.retention).filter(|duration| !retained(duration)), database: None, from }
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
                    (Some(name), Some(_)) => Err(A::Error::custom(homed_elsewhere(name))),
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

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "The roles an app holds at its environment's directory beside a resource server's, each stated by its field.")]
#[serde(default, deny_unknown_fields)]
pub struct Identity {
    #[schemars(description = "Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and \
        public with PKCE on a `files` app.")]
    #[schemars(with = "Option<String>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(default, deserialize_with = "optional_route_path")]
    pub callback: Option<HttpPath> = None,
    #[schemars(description = "Redirects of a native client, given a client of its own where it lists one: none unless stated.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub native: Vec<Redirect> = Vec::new(),
}

#[nutype(
    validate(with = redirected, error = Refusal),
    derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Redirect(String);

described! {
    Redirect => "A redirect of a native client: an absolute URI of its own scheme or of `https`, or of `http` to `localhost` or a loopback address.",
}

// --- [CODECS] --------------------------------------------------------------------------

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

#[must_use]
pub const fn shared(request: &Request) -> Option<&Name> {
    match request.sharing() {
        Some((name, _)) => Some(name),
        None => None,
    }
}

fn worded(schema: &mut Schema) {
    match schema.get_mut("anyOf") {
        Some(Value::Array(forms)) => Some(forms),
        _ => None,
    }
    .into_iter()
    .for_each(|forms| forms.push(json!({ "description": "A queue its app alone holds, kept at its default retention.", "type": "string", "const": <&str>::from(RequestTag::Queue) })));
}

fn retained(retention: &Duration) -> bool { *retention == RETENTION }

fn homed_elsewhere(name: Name) -> Refusal { unhonored(Subject::Owner(Owner::Backend { name }), Field::Database, By::Homed, &Subject::Backend) }

fn redirected(uri: &str) -> Result<(), Refusal> {
    let refused = |rule| Refusal::Value { rule, found: uri.to_owned() };
    let parsed = Url::parse(uri).map_err(|reason| refused(Rule::Uri(reason)))?;
    match (parsed.scheme(), parsed.host()) {
        ("http", Some(Host::Domain("localhost"))) => Ok(()),
        ("http", Some(Host::Ipv4(address))) if address.is_loopback() => Ok(()),
        ("http", Some(Host::Ipv6(address))) if address.is_loopback() => Ok(()),
        ("http", Some(Host::Domain(_) | Host::Ipv4(_) | Host::Ipv6(_)) | None) => Err(refused(Rule::Redirect)),
        (_, _) => Ok(()),
    }
}
