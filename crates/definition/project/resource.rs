use core::num::NonZero;

use itertools::Either;

use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Key, Label, Name};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment};
use crate::resource::bucket::Bucket;
use crate::resource::message::Message;
use crate::resource::postgres::Postgres;
use crate::resource::queue::{Queue, Receive, Received, Role};
use crate::resource::stream::Stream;
use crate::route::RoutePath;
use crate::schema::{Annotation, builder, record};

// --- [MODULES] -------------------------------------------------------------------------

pub mod bucket;
pub mod connection;
pub mod message;
pub mod postgres;
pub mod queue;
pub mod stream;

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default, PartialOrd, Ord)]
#[schemars(description = "Identity provider registration for an app.")]
pub struct Identity {
    #[schemars(description = "Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.")]
    #[schemars(transform = Annotation::Inferred)]
    pub callback: Option<RoutePath> = None,
}

#[record(strum::EnumTryAs, strum::IntoStaticStr, derive_more::From)]
#[schemars(description = "Resource or process endpoint an app needs. Named buckets and queues are shared across apps in the backend.")]
#[strum(serialize_all = "lowercase")]
pub enum Request {
    #[schemars(description = "A PostgreSQL database.", transform = builder(&[]))]
    Postgres(Postgres),
    #[schemars(description = "Object storage bucket. A name lets apps in the backend request the same bucket. An unnamed bucket belongs to its app.", transform = builder(&["name"]))]
    Bucket(Bucket),
    #[schemars(description = "Cache with isolated keys and pub/sub channels. The server can evict cached keys.", transform = builder(&[]))]
    #[from(skip)]
    Cache(ResourceOptions),
    #[schemars(description = "Durable key-value storage for data such as sessions and locks. Keys remain until deleted or expired.", transform = builder(&[]))]
    #[from(skip)]
    Kv(ResourceOptions),
    #[schemars(description = "Append-only event stream with configurable retention.", transform = builder(&[]))]
    Stream(Stream),
    #[schemars(description = "Job queue. A named queue is for sending jobs. An unnamed queue belongs to the app, which can send and receive jobs.", transform = builder(&["name"]))]
    Queue(Queue),
    #[schemars(description = "Receive and process jobs from a named queue. Exactly one app can receive from each named queue.", transform = builder(&["queue"]))]
    Receive(Receive),
    #[schemars(description = "Request sign-in for an app. Identity provider deployment is unavailable.", transform = builder(&[]))]
    Identity(Identity),
    #[schemars(description = "Another app's process, reached through its address.")]
    Process(ProcessReference),
}

macro_rules! options {
    ($request:expr) => {
        match $request {
            Self::Postgres(Postgres { options, .. })
            | Self::Bucket(Bucket { options, .. })
            | Self::Cache(options)
            | Self::Kv(options)
            | Self::Stream(Stream { options, .. })
            | Self::Queue(Queue { options, .. })
            | Self::Receive(Receive { queue: Received { options, .. }, .. }) => Some(options),
            Self::Identity(_) | Self::Process(_) => None,
        }
    };
}

impl Request {
    #[must_use]
    pub fn address(&self, app: &Id<{ Kind::App }>, key: &Key) -> Address {
        let own = |segment| Address::from(app).child(segment);
        let shared = |name: Option<&Name>, segment: fn(Label) -> Segment| name.map_or_else(|| own(segment(key.into())), |name| segment(name.into()).into());
        match self {
            Self::Postgres(_) => own(Segment::Database(key.clone())),
            Self::Cache(_) => own(Segment::Cache(key.clone())),
            Self::Kv(_) => own(Segment::Kv(key.clone())),
            Self::Stream(_) => own(Segment::Stream(key.clone())),
            Self::Identity(_) => own(Segment::Identity(key.clone())),
            Self::Bucket(bucket) => shared(bucket.name.as_ref(), Segment::Bucket),
            Self::Queue(queue) => shared(queue.name.as_ref(), Segment::Queue),
            Self::Receive(receive) => shared(Some(&receive.queue.name), Segment::Queue),
            Self::Process(reference) => reference.into(),
        }
    }

    #[must_use]
    pub const fn options(&self) -> Option<&ResourceOptions> { options!(self) }

    #[must_use]
    pub fn managed(mut self, stated: ResourceOptions) -> Self {
        if let Some(options) = options!(&mut self) {
            *options = stated;
        }
        self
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

    #[must_use]
    pub const fn message(&self) -> Option<&Message> {
        match self {
            Self::Queue(Queue { message, .. }) | Self::Receive(Receive { queue: Received { message, .. }, .. }) | Self::Stream(Stream { message, .. }) => message.as_ref(),
            _ => None,
        }
    }

    pub(crate) fn sharing(&self) -> Option<impl Eq> {
        match self {
            Self::Queue(Queue { name: Some(_), retention, message, options, .. }) | Self::Receive(Receive { queue: Received { retention, message, options, .. }, .. }) =>
                Some(Either::Left((retention, message, options))),
            Self::Bucket(bucket @ Bucket { name: Some(_), .. }) => Some(Either::Right(bucket)),
            _ => None,
        }
    }
}

impl From<&Request> for ServiceKind {
    fn from(value: &Request) -> Self {
        match value {
            Request::Postgres(_) => Self::Resource(ResourceKind::Postgres),
            Request::Bucket(_) => Self::Resource(ResourceKind::Bucket),
            Request::Cache(_) => Self::Resource(ResourceKind::Cache),
            Request::Kv(_) => Self::Resource(ResourceKind::Kv),
            Request::Stream(_) => Self::Resource(ResourceKind::Stream),
            Request::Queue(_) | Request::Receive(_) => Self::Queue,
            Request::Identity(_) => Self::Resource(ResourceKind::Identity),
            Request::Process(_) => Self::Process,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn retention() -> Duration { const { Duration::from_secs(NonZero::new(7 * 86_400).unwrap()) } }
