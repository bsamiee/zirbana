use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Either;

use crate::hosting::ServiceKind;
use crate::names::{Key, RoutePath, text};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment};
use crate::resource::bucket::Bucket;
use crate::resource::connection::{Capability, Client, Interface};
use crate::resource::message::Message;
use crate::resource::postgres::Postgres;
use crate::resource::queue::{Queue, Receive, Received};
use crate::resource::stream::Stream;
use crate::schema::{builder, record};

// --- [MODULES] -------------------------------------------------------------------------

pub mod bucket;
pub mod connection;
pub mod message;
pub mod postgres;
pub mod queue;
pub mod stream;

// --- [VALUES] --------------------------------------------------------------------------

const WEEK: Duration = Duration::from_secs(const { NonZero::new(7 * 86_400).unwrap() });

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default, PartialOrd, Ord)]
#[schemars(description = "Identity provider registration for an app.")]
pub struct Identity {
    #[schemars(description = "Sign-in callback path. Apps with a process register a confidential client. Static file apps register a public client using PKCE.")]
    pub callback: Option<RoutePath> = None,
}

#[record(Default)]
#[schemars(description = "Durable key-value storage with isolated keys and pub/sub channels.")]
pub struct Kv {
    #[schemars(description = "What a sanitized copy of these keys leaves out. State `{}` to copy all of them. Omit to keep them where they are, so a copy starts empty.")]
    pub copies: Option<Copies> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record(Default)]
#[schemars(description = "What a sanitized copy of an environment's data, from which a checkout or preview starts, leaves out.")]
pub struct Copies {
    #[schemars(description = "Keys or object names that stay behind, such as `session:*`, as the app writes them.")]
    pub omit: BTreeSet<KeyPattern> = BTreeSet::new(),
}

impl Copies {
    pub fn omits(&self, name: &[u8]) -> bool { self.omit.iter().any(|KeyPattern(pattern)| matches(pattern.as_bytes(), name)) }
}

text! {
    KeyPattern(named "a key or object name such as `session:*`, where `*` stands for any characters", r"[^\x00]+");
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
    Kv(Kv),
    #[schemars(description = "Append-only event stream that keeps its entries for a declared time.", transform = builder(&[]))]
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
            | Self::Kv(Kv { options, .. })
            | Self::Stream(Stream { options, .. })
            | Self::Queue(Queue { options, .. })
            | Self::Receive(Receive { queue: Received { options, .. }, .. }) => Some(options),
            Self::Identity(_) | Self::Process(_) => None,
        }
    };
}

impl Request {
    pub fn segment(&self, key: &Key) -> Option<Segment> { Interface::new(self, Client::Confidential).facts().segment.map(|(_, segment)| segment(key)) }

    pub fn address(&self, app: &Id<{ Kind::App }>, key: &Key) -> Address {
        match self {
            Self::Bucket(Bucket { name: Some(name), .. }) => Segment::Bucket(name.into()).into(),
            Self::Queue(Queue { name: Some(name), .. }) | Self::Receive(Receive { queue: Received { name, .. }, .. }) => Segment::Queue(name.into()).into(),
            Self::Process(reference) => reference.into(),
            request => Address::from(app).join(request.segment(key)),
        }
    }

    pub const fn options(&self) -> Option<&ResourceOptions> { options!(self) }
    pub const fn capabilities(&self) -> &'static [Capability] { Interface::new(self, Client::Confidential).capabilities() }
    pub fn message(&self) -> Option<&Message> { self.messages()?.0 }

    pub const fn is_copied(&self) -> bool {
        match self {
            Self::Postgres(Postgres { copies, .. }) => copies.is_some(),
            Self::Bucket(Bucket { copies, .. }) | Self::Kv(Kv { copies, .. }) => copies.is_some(),
            Self::Cache(_) | Self::Stream(_) | Self::Queue(_) | Self::Receive(_) | Self::Identity(_) | Self::Process(_) => false,
        }
    }

    pub fn managed(mut self, stated: ResourceOptions) -> Self {
        if let Some(options) = options!(&mut self) {
            *options = stated;
        }
        self
    }

    pub(crate) const fn messages(&self) -> Option<(Option<&Message>, Option<&Key>)> {
        match self {
            Self::Queue(Queue { message, database, .. }) | Self::Receive(Receive { queue: Received { message, .. }, database }) | Self::Stream(Stream { message, database, .. }) =>
                Some((message.as_ref(), database.as_ref())),
            Self::Postgres(_) | Self::Bucket(_) | Self::Cache(_) | Self::Kv(_) | Self::Identity(_) | Self::Process(_) => None,
        }
    }

    pub(crate) fn sharing(&self) -> Option<impl Eq> {
        match self {
            Self::Queue(Queue { name: Some(_), keep, message, options, .. }) | Self::Receive(Receive { queue: Received { keep, message, options, .. }, .. }) =>
                Some(Either::Left((keep, message, options))),
            Self::Bucket(bucket @ Bucket { name: Some(_), .. }) => Some(Either::Right(bucket)),
            _ => None,
        }
    }
}

impl From<&Request> for ServiceKind {
    fn from(value: &Request) -> Self { Interface::new(value, Client::Confidential).kind() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn matches(pattern: &[u8], name: &[u8]) -> bool {
    let mut parts = pattern.split(|&byte| byte == b'*');
    match (parts.next(), parts.next_back()) {
        (Some(first), Some(last)) => {
            let inner = name.strip_prefix(first).and_then(|rest| rest.strip_suffix(last));
            let mut between = parts.filter(|part| !part.is_empty());
            inner.and_then(|inner| between.try_fold(inner, |rest, part| rest.get(rest.windows(part.len()).position(|window| window == part)? + part.len()..))).is_some()
        }
        (whole, _) => whole == Some(name),
    }
}
