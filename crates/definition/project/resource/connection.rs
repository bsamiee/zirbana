use strum::VariantArray;

use crate::app::Setting;
use crate::app::source::Source;
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Key, VariableName};
use crate::resource::identity::Identity;
use crate::resource::queue::Queue;
use crate::resource::{Request, postgres};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Connection<'app> {
    pub kind: ServiceKind,
    pub interface: Interface,
    pub variable: VariableName,
    pub fields: Vec<Field>,
    pub request: &'app Request,
}

impl<'app> Connection<'app> {
    pub(crate) fn new(key: &Key, request: &'app Request, source: &Source) -> Self {
        let (interface, variable) = (Interface::new(request, source), VariableName::from(key));
        let is_published = matches!(source, Source::Files(_));
        let fields = interface.properties().iter().map(|&property| Field { property, variable: variable.suffixed(property), encoding: interface.encoding(property) });
        let fields = fields.filter(|field| !(is_published && field.encoding == Encoding::Secret)).collect();
        Self { kind: interface.kind(), interface, variable, fields, request }
    }
}

#[derive(Debug)]
pub struct Field {
    pub property: Property,
    pub variable: VariableName,
    pub encoding: Encoding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::VariantArray, derive_more::Display)]
pub enum Interface {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    KeyValue,
    Queue,
    QueueSender,
    QueueReceiver,
    Stream,
    Identity,
    IdentityPublicClient,
    IdentityConfidentialClient,
    Process,
}

impl Interface {
    const fn new(request: &Request, source: &Source) -> Self {
        match (request, source) {
            (Request::Postgres(_), _) => Self::RelationalDatabase,
            (Request::Bucket(_), _) => Self::ObjectStorage,
            (Request::Cache(_), _) => Self::Cache,
            (Request::Kv(_), _) => Self::KeyValue,
            (Request::Queue(Queue { name: None, .. }), _) => Self::Queue,
            (Request::Queue(_), _) => Self::QueueSender,
            (Request::Receive(_), _) => Self::QueueReceiver,
            (Request::Stream(_), _) => Self::Stream,
            (Request::Identity(Identity { callback: None, .. }), _) => Self::Identity,
            (Request::Identity(_), Source::Files(_)) => Self::IdentityPublicClient,
            (Request::Identity(_), Source::Base(_) | Source::Image(_)) => Self::IdentityConfidentialClient,
            (Request::Process(_), _) => Self::Process,
        }
    }

    #[must_use]
    pub const fn kind(self) -> ServiceKind {
        match self {
            Self::RelationalDatabase => ServiceKind::Resource(ResourceKind::Postgres),
            Self::ObjectStorage => ServiceKind::Resource(ResourceKind::Bucket),
            Self::Cache => ServiceKind::Resource(ResourceKind::Cache),
            Self::KeyValue => ServiceKind::Resource(ResourceKind::Kv),
            Self::Queue | Self::QueueSender | Self::QueueReceiver => ServiceKind::Queue,
            Self::Stream => ServiceKind::Resource(ResourceKind::Stream),
            Self::Identity | Self::IdentityPublicClient | Self::IdentityConfidentialClient => ServiceKind::Resource(ResourceKind::Identity),
            Self::Process => ServiceKind::Process,
        }
    }

    #[must_use]
    pub const fn role(self) -> Option<&'static str> {
        match self {
            Self::Queue => Some("private"),
            Self::QueueSender => Some("sender"),
            Self::QueueReceiver => Some("receiver"),
            Self::IdentityPublicClient => Some("public-client"),
            Self::IdentityConfidentialClient => Some("confidential-client"),
            Self::RelationalDatabase | Self::ObjectStorage | Self::Cache | Self::KeyValue | Self::Stream | Self::Identity | Self::Process => None,
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::RelationalDatabase => "PostgreSQL database.",
            Self::ObjectStorage => "Bucket behind the S3 API.",
            Self::Cache => "Keys and channels of a cache, which can evict them.",
            Self::KeyValue => "Keys and channels that stay until they are deleted or expire.",
            Self::Queue => "Queue of this app alone, which sends and receives.",
            Self::QueueSender => "Queue this app sends to and another app receives from.",
            Self::QueueReceiver => "Queue this app receives from.",
            Self::Stream => "Event stream this app publishes and subscribes to.",
            Self::Identity => "Identity provider whose tokens this app verifies.",
            Self::IdentityPublicClient => "Identity provider that signs users in to this app, which holds no secret.",
            Self::IdentityConfidentialClient => "Identity provider that signs users in to this app.",
            Self::Process => "Process of another app.",
        }
    }

    #[must_use]
    pub const fn properties(self) -> &'static [Property] {
        use Property::{
            AccessKeyId, App, Audience, Bucket, Callback, ClientId, ClientSecret, Database, DiscoveryUrl, Endpoint, ForcePathStyle, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port, Prefix,
            ReadUrl, Region, RequestChecksumCalculation, Scopes, SecretAccessKey, Store, Tls, Url, User,
        };
        match self {
            Self::RelationalDatabase => &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls],
            Self::ObjectStorage => &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls, ForcePathStyle, RequestChecksumCalculation],
            Self::Cache | Self::KeyValue => &[Host, Port, User, Password, Prefix, Url, Tls],
            Self::Queue | Self::QueueSender | Self::QueueReceiver => &[Store, Url, PoolUrl, Name, Tls],
            Self::Stream => &[Store, Url, PoolUrl, Name, App, Tls],
            Self::Identity => &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls],
            Self::IdentityPublicClient => &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls, ClientId, Callback],
            Self::IdentityConfidentialClient => &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls, ClientId, ClientSecret, Callback, Scopes],
            Self::Process => &[Host, Port, Url],
        }
    }

    #[must_use]
    pub const fn describe(self, property: Property) -> Option<&'static str> {
        match (self, property) {
            (Self::RelationalDatabase | Self::Queue | Self::QueueSender | Self::QueueReceiver | Self::Stream, Property::Url) =>
                Some("Direct connection, for session state, `LISTEN` and advisory locks."),
            (_, Property::PoolUrl) => Some("Connection through the transaction pool, for request handlers and workers."),
            (_, Property::ReadUrl) => Some("Connection of a role that only reads, to the reader endpoint or the primary."),
            (_, Property::Prefix) => Some("Start of every key and channel this app can use."),
            (_, Property::Store) => Some("Service that holds the messages, such as `postgres`."),
            (_, Property::App) => Some("Name of this app, which starts the name of each of its subscriptions."),
            (_, Property::Tls) => Some("Whether the server proves its name with a certificate."),
            (_, Property::ForcePathStyle) => Some("Whether the bucket is named in the path of a URL in place of its host."),
            (_, Property::RequestChecksumCalculation) => Some("When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`."),
            (_, Property::Audience) => Some("Value the `aud` claim of a token must hold."),
            (_, Property::JwksUrl) => Some("Address of the keys that sign tokens."),
            (_, Property::Callback) => Some("Address the provider returns a user to after sign-in."),
            (_, Property::Scopes) => Some("Scopes to request, separated by spaces."),
            _ => None,
        }
    }

    #[must_use]
    pub const fn encoding(self, property: Property) -> Encoding {
        match (self, property) {
            (Self::Process, Property::Url) => Encoding::Text,
            (_, Property::Password | Property::Url | Property::PoolUrl | Property::ReadUrl | Property::SecretAccessKey | Property::ClientSecret) => Encoding::Secret,
            (_, Property::Port) => Encoding::Port,
            (_, Property::Tls | Property::ForcePathStyle) => Encoding::Flag,
            _ => Encoding::Text,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, derive_more::Display)]
pub enum Encoding {
    Text,
    Secret,
    Port,
    Flag,
    Integer,
}

impl From<&Setting> for Encoding {
    fn from(value: &Setting) -> Self {
        match value {
            Setting::Secret {} => Self::Secret,
            Setting::Plain(postgres::Setting::Text(_)) => Self::Text,
            Setting::Plain(postgres::Setting::Integer(_)) => Self::Integer,
            Setting::Plain(postgres::Setting::Boolean(_)) => Self::Flag,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "SCREAMING_SNAKE_CASE")]
#[from_str(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Property {
    Host,
    Port,
    User,
    Password,
    Database,
    Url,
    PoolUrl,
    Endpoint,
    Region,
    Bucket,
    AccessKeyId,
    SecretAccessKey,
    ForcePathStyle,
    RequestChecksumCalculation,
    Prefix,
    Store,
    Name,
    App,
    ReadUrl,
    Tls,
    Issuer,
    DiscoveryUrl,
    JwksUrl,
    Audience,
    ClientId,
    ClientSecret,
    Callback,
    Scopes,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn properties(kind: ServiceKind) -> &'static [Property] { Interface::VARIANTS.iter().find(|interface| interface.kind() == kind).map_or(&[], |interface| interface.properties()) }
