use core::num::NonZero;

use crate::hosting::ServiceKind;
use crate::names::{Key, Label};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment};
use crate::resource::bucket::Bucket;
use crate::resource::identity::Identity;
use crate::resource::postgres::Postgres;
use crate::resource::queue::{Queue, Receive, Role};
use crate::resource::stream::Stream;
use crate::schema::{builder, record};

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

#[record(strum::IntoStaticStr)]
#[schemars(description = "Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend.")]
#[strum(serialize_all = "lowercase")]
pub enum Request {
    #[schemars(description = "A PostgreSQL database.", transform = builder(&[]))]
    Postgres(Postgres),
    #[schemars(description = "Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.", transform = builder(&["name"]))]
    Bucket(Bucket),
    #[schemars(description = "Cache with isolated keys and pub/sub channels. The server can evict cached keys.", transform = builder(&[]))]
    Cache(KeySpace),
    #[schemars(description = "Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.", transform = builder(&[]))]
    Kv(KeySpace),
    #[schemars(description = "Append-only event stream with configurable retention.", transform = builder(&[]))]
    Stream(Stream),
    #[schemars(description = "Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.", transform = builder(&["name"]))]
    Queue(Queue),
    #[schemars(description = "Receive and process jobs from a named queue. Exactly one app can receive from each named queue.", transform = builder(&["queue"]))]
    Receive(Receive),
    #[schemars(description = "Request sign-in for an app or native client. Identity provider deployment is unavailable.", transform = builder(&[]))]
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
            Self::Bucket(Bucket { name: Some(name), .. }) => Segment::Bucket(Label::from(name)).into(),
            Self::Bucket(_) => Address::from(app).child(Segment::Bucket(Label::from(key))),
            Self::Queue(Queue { name: Some(name), .. }) | Self::Receive(Receive { queue: Queue { name: Some(name), .. }, .. }) => Segment::Queue(Label::from(name)).into(),
            Self::Queue(_) | Self::Receive(_) => Address::from(app).child(Segment::Queue(Label::from(key))),
            Self::Process(reference) => Address::from(reference),
        }
    }

    #[must_use]
    pub fn managed(mut self, stated: ResourceOptions) -> Self {
        match &mut self {
            Self::Postgres(Postgres { options, .. })
            | Self::Bucket(Bucket { options, .. })
            | Self::Cache(KeySpace { options })
            | Self::Kv(KeySpace { options })
            | Self::Stream(Stream { options, .. })
            | Self::Queue(Queue { options, .. })
            | Self::Receive(Receive { queue: Queue { options, .. }, .. }) => *options = stated,
            Self::Identity(_) | Self::Process(_) => (),
        }
        self
    }

    #[must_use]
    pub const fn options(&self) -> Option<&ResourceOptions> {
        match self {
            Self::Postgres(Postgres { options, .. })
            | Self::Bucket(Bucket { options, .. })
            | Self::Cache(KeySpace { options })
            | Self::Kv(KeySpace { options })
            | Self::Stream(Stream { options, .. })
            | Self::Queue(Queue { options, .. })
            | Self::Receive(Receive { queue: Queue { options, .. }, .. }) => Some(options),
            Self::Identity(_) | Self::Process(_) => None,
        }
    }

    #[must_use]
    pub const fn queue_role(&self) -> Option<Role> {
        match self {
            Self::Queue(Queue { name: None, .. }) => Some(Role::Private),
            Self::Queue(_) => Some(Role::Sender),
            Self::Receive(_) => Some(Role::Receiver),
            _ => None,
        }
    }

    pub(crate) const fn sharing(&self) -> Option<Sharing<'_>> {
        match self {
            Self::Queue(Queue { name: Some(_), retention, options, .. }) | Self::Receive(Receive { queue: Queue { retention, options, .. }, .. }) => Some(Sharing::Queue(*retention, options)),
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

#[record(Default)]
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
