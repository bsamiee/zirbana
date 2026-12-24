use core::num::NonZero;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::hosting::ServiceKind;
use crate::names::{Key, Label};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment};
use crate::resource::bucket::Bucket;
use crate::resource::identity::Identity;
use crate::resource::postgres::Postgres;
use crate::resource::queue::{Named, Private, Queue, Receive, Received, Role};
use crate::resource::stream::Stream;
use crate::schema::Annotation;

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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, strum::IntoStaticStr)]
#[schemars(description = "Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend.")]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Request {
    #[schemars(description = "A PostgreSQL database.")]
    #[schemars(transform = Annotation::Builder { name: "postgres", module: "zirbana", positional: vec![] })]
    Postgres(Postgres),
    #[schemars(description = "Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.")]
    #[schemars(transform = Annotation::Builder { name: "bucket", module: "zirbana", positional: vec!["name"] })]
    Bucket(Bucket),
    #[schemars(description = "Cache with isolated keys and pub/sub channels. The server can evict cached keys.")]
    #[schemars(transform = Annotation::Builder { name: "cache", module: "zirbana", positional: vec![] })]
    Cache(KeySpace),
    #[schemars(description = "Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.")]
    #[schemars(transform = Annotation::Builder { name: "kv", module: "zirbana", positional: vec![] })]
    Kv(KeySpace),
    #[schemars(description = "Append-only event stream with configurable retention.")]
    #[schemars(transform = Annotation::Builder { name: "stream", module: "zirbana", positional: vec![] })]
    Stream(Stream),
    #[schemars(description = "Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.")]
    #[schemars(transform = Annotation::Builder { name: "queue", module: "zirbana", positional: vec!["name"] })]
    Queue(Queue),
    #[schemars(description = "Receive and process jobs from a named queue. Exactly one app can receive from each named queue.")]
    #[schemars(transform = Annotation::Builder { name: "receive", module: "zirbana", positional: vec!["queue"] })]
    Receive(Receive),
    #[schemars(description = "Request sign-in for an app or native client. Identity provider deployment is unavailable.")]
    #[schemars(transform = Annotation::Builder { name: "identity", module: "zirbana", positional: vec![] })]
    Identity(Identity),
    #[schemars(description = "Another app's process, reached through its address.")]
    Process(ProcessReference),
}

impl Request {
    #[must_use]
    pub fn address(&self, app: &Id<{ Kind::App }>, key: &Key) -> Address {
        let held = |segment: fn(Key) -> Segment| Address::from(app).child(segment(key.clone()));
        match self {
            Self::Postgres(_) => held(Segment::Database),
            Self::Cache(_) => held(Segment::Cache),
            Self::Kv(_) => held(Segment::Kv),
            Self::Stream(_) => held(Segment::Stream),
            Self::Identity(_) => held(Segment::Identity),
            Self::Bucket(Bucket { name: None, .. }) => Address::from(app).child(Segment::Bucket(Label::from(key))),
            Self::Queue(Queue::Private(_)) => Address::from(app).child(Segment::Queue(Label::from(key))),
            Self::Bucket(Bucket { name: Some(name), .. }) => Segment::Bucket(Label::from(name)).into(),
            Self::Queue(Queue::Named(Named { name, .. })) | Self::Receive(Receive { queue: Received { name, .. }, .. }) => Segment::Queue(Label::from(name)).into(),
            Self::Process(reference) => Address::from(reference),
        }
    }

    #[must_use]
    pub const fn options(&self) -> Option<&ResourceOptions> {
        match self {
            Self::Postgres(Postgres { options, .. })
            | Self::Bucket(Bucket { options, .. })
            | Self::Cache(KeySpace { options })
            | Self::Kv(KeySpace { options })
            | Self::Stream(Stream { options, .. })
            | Self::Queue(Queue::Private(Private { options, .. }) | Queue::Named(Named { options, .. }))
            | Self::Receive(Receive { queue: Received { options, .. }, .. }) => Some(options),
            Self::Identity(_) | Self::Process(_) => None,
        }
    }

    #[must_use]
    pub const fn queue_role(&self) -> Option<Role> {
        match self {
            Self::Queue(Queue::Private(_)) => Some(Role::Private),
            Self::Queue(Queue::Named(_)) => Some(Role::Sender),
            Self::Receive(_) => Some(Role::Receiver),
            _ => None,
        }
    }

    pub(crate) const fn sharing(&self) -> Option<Sharing<'_>> {
        match self {
            Self::Queue(Queue::Named(Named { retention, options, .. })) | Self::Receive(Receive { queue: Received { retention, options, .. }, .. }) => Some(Sharing::Queue(*retention, options)),
            Self::Bucket(options @ Bucket { name: Some(_), .. }) => Some(Sharing::Bucket(options)),
            _ => None,
        }
    }
}

impl From<&Request> for ServiceKind {
    fn from(value: &Request) -> Self {
        match value {
            Request::Postgres(_) => Self::RelationalDatabase,
            Request::Bucket(_) => Self::ObjectStorage,
            Request::Cache(_) => Self::Cache,
            Request::Kv(_) => Self::KeyValue,
            Request::Stream(_) => Self::Stream,
            Request::Queue(_) | Request::Receive(_) => Self::Queue,
            Request::Identity(_) => Self::Identity,
            Request::Process(_) => Self::Process,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(description = "Isolated keys and channels on a shared key-value server.")]
pub struct KeySpace {
    #[serde(flatten)]
    pub options: ResourceOptions,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sharing<'request> {
    Queue(Duration, &'request ResourceOptions),
    Bucket(&'request Bucket),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn retention() -> Duration { RETENTION }

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

fn is_default_retention(retention: &Duration) -> bool { *retention == RETENTION }
