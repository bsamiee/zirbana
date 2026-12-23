use core::num::NonZero;

use schemars::{JsonSchema, Schema};
use serde::de::{Error, IntoDeserializer, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use serde_with::DeserializeAs;

use crate::decoding::{ExternallyTagged, Tagged};
use crate::names::Name;
use crate::quantities::Duration;
use crate::reference::{ProcessField, ProcessReference};
use crate::resource::bucket::Bucket;
use crate::resource::identity::Identity;
use crate::resource::postgres::Postgres;
use crate::resource::queue::{Named, Queue, Receive, Role};
use crate::resource::stream::Stream;
use crate::schema::Annotation;
use crate::service::ServiceKind;

// --- [MODULES] -------------------------------------------------------------------------

pub mod bucket;
pub mod connection;
pub mod identity;
pub mod postgres;
pub mod queue;
pub mod stream;

// --- [VALUES] --------------------------------------------------------------------------

const RETENTION: Duration = Duration::from_secs(NonZero::new(7 * 86_400).unwrap());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema, strum::EnumDiscriminants)]
#[schemars(description = "A service share or process reference. An unnamed share is private to its app. A named bucket or queue belongs to the backend.")]
#[schemars(rename_all = "lowercase", transform = queue_without_options)]
#[strum_discriminants(name(RequestTag), vis(pub(super)), derive(Deserialize, strum::IntoStaticStr))]
#[strum_discriminants(serde(rename_all = "lowercase", variant_identifier), strum(serialize_all = "lowercase", const_into_str))]
pub enum Request {
    #[schemars(description = "A PostgreSQL database.")]
    #[schemars(transform = Annotation::Builder { name: "postgres", module: "zirbana", positional: vec![] })]
    Postgres(Postgres),
    #[schemars(description = "A bucket of object storage, with how its objects are served and kept, which the backend owns where it states a name \
        and every app that passes it shares, and its app alone holds otherwise.")]
    #[schemars(transform = Annotation::Builder { name: "bucket", module: "zirbana", positional: vec!["name"] })]
    Bucket(Bucket),
    #[schemars(description = "Key prefix on the server every app's cache shares, its keys evicted at any time, and pub/sub on its channels.")]
    #[schemars(transform = Annotation::Builder { name: "cache", module: "zirbana", positional: vec![] })]
    Cache,
    #[schemars(description = "Key-value data kept until its time passes or a client deletes it, never evicted, sessions and locks among it.")]
    #[schemars(transform = Annotation::Builder { name: "kv", module: "zirbana", positional: vec![] })]
    Kv,
    #[schemars(description = "A stream, with how long it keeps an entry no group read.")]
    #[schemars(transform = Annotation::Builder { name: "stream", module: "zirbana", positional: vec![] })]
    Stream(Stream),
    #[schemars(description = "A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone \
        holds and receives otherwise.")]
    #[schemars(transform = Annotation::Builder { name: "queue", module: "zirbana", positional: vec!["name"] })]
    Queue(Queue),
    #[schemars(description = "A queue the backend owns, which this app alone receives and works, every other app naming it sending to it.")]
    #[schemars(transform = Annotation::Builder { name: "receive", module: "zirbana", positional: vec!["queue"] })]
    Receive(Receive),
    #[schemars(description = "The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a \
        sign-in client where it states one.")]
    #[schemars(transform = Annotation::Builder { name: "identity", module: "zirbana", positional: vec![] })]
    Identity(Identity),
    #[schemars(untagged)]
    Process(ProcessReference),
}

impl Request {
    #[must_use]
    pub const fn queue_role(&self) -> Option<Role> {
        match self {
            Self::Queue(Queue::Private { .. }) => Some(Role::Private),
            Self::Queue(Queue::Named { .. }) => Some(Role::Sender),
            Self::Receive(_) => Some(Role::Receiver),
            _ => None,
        }
    }

    pub(crate) const fn sharing(&self) -> Option<(&Name, Sharing<'_>)> {
        match self {
            Self::Queue(Queue::Named { queue: Named { name, retention }, .. }) | Self::Receive(Receive { queue: Named { name, retention }, .. }) => Some((name, Sharing::Queue(*retention))),
            Self::Bucket(options @ Bucket { name: Some(name), .. }) => Some((name, Sharing::Bucket(options))),
            Self::Queue(Queue::Private { .. }) | Self::Bucket(Bucket { name: None, .. }) | Self::Postgres(_) | Self::Cache | Self::Kv | Self::Stream(_) | Self::Identity(_) | Self::Process(_) => None,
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

impl From<&Request> for ServiceKind {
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

#[derive(Deserialize)]
#[serde(untagged)]
enum RequestField {
    Process(ProcessField),
    Tag(RequestTag),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sharing<'request> {
    Queue(Duration),
    Bucket(&'request Bucket),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn shared(request: &Request) -> Option<&Name> {
    match request.sharing() {
        Some((name, _)) => Some(name),
        None => None,
    }
}

pub(crate) const fn database_reference() -> Annotation<'static> {
    _ = core::mem::offset_of!(crate::app::App, needs);
    Annotation::Key { field: stringify!(needs), tag: Some(RequestTag::Postgres.into_str()) }
}

fn queue_without_options(schema: &mut Schema) {
    match schema.get_mut("anyOf") {
        Some(Value::Array(forms)) => Some(forms),
        _ => None,
    }
    .into_iter()
    .for_each(|forms| forms.push(json!({ "description": "A queue its app alone holds, kept at its default retention.", "type": "string", "const": <&str>::from(RequestTag::Queue) })));
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

fn is_default_retention(retention: &Duration) -> bool { *retention == RETENTION }
