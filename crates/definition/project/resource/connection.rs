use heck::ToLowerCamelCase;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;

use crate::app::Setting;
use crate::app::source::Source;
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Key, VariableName};
use crate::resource::queue::Queue;
use crate::resource::{Identity, Request};
use crate::schema::Annotation;
use crate::values::SettingValue;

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
        let fields = interface
            .properties()
            .iter()
            .filter_map(|&property| {
                let encoding = interface.encoding(property);
                (encoding.is_public() || !matches!(source, Source::Files(_))).then(|| Field { property, variable: variable.suffixed(property), encoding })
            })
            .collect();
        Self { kind: interface.kind(), interface, variable, fields, request }
    }
}

#[derive(Debug)]
pub struct Field {
    pub property: Property,
    pub variable: VariableName,
    pub encoding: Encoding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::VariantArray, derive_more::Display)]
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
    pub(crate) fn program() -> Annotation<'static> {
        let fields = Self::VARIANTS.iter().map(|interface| {
            let tag = match (interface, interface.kind()) {
                (Self::QueueReceiver, _) => "receive".to_owned(),
                (Self::IdentityPublicClient | Self::IdentityConfidentialClient, _) => interface.to_string().to_lower_camel_case(),
                (_, ServiceKind::Resource(kind)) => kind.to_string(),
                (_, kind) => kind.to_string(),
            };
            (tag, interface.properties().iter().map(move |&field| (field.to_string().to_lower_camel_case(), interface.encoding(field))))
        });
        Annotation::Program(crate::errors::grouped(fields))
    }

    const fn new(request: &Request, source: &Source) -> Self {
        match request {
            Request::Postgres(_) => Self::RelationalDatabase,
            Request::Bucket(_) => Self::ObjectStorage,
            Request::Cache(_) => Self::Cache,
            Request::Kv(_) => Self::KeyValue,
            Request::Queue(Queue { name: None, .. }) => Self::Queue,
            Request::Queue(_) => Self::QueueSender,
            Request::Receive(_) => Self::QueueReceiver,
            Request::Stream(_) => Self::Stream,
            Request::Identity(Identity { callback: None }) => Self::Identity,
            Request::Identity(_) if matches!(source, Source::Files(_)) => Self::IdentityPublicClient,
            Request::Identity(_) => Self::IdentityConfidentialClient,
            Request::Process(_) => Self::Process,
        }
    }

    const fn terms(self) -> (ServiceKind, Option<&'static str>, &'static str) {
        match self {
            Self::RelationalDatabase => (ServiceKind::Resource(ResourceKind::Postgres), None, "PostgreSQL database."),
            Self::ObjectStorage => (ServiceKind::Resource(ResourceKind::Bucket), None, "Bucket behind the S3 API."),
            Self::Cache => (ServiceKind::Resource(ResourceKind::Cache), None, "Keys and channels of a cache, which can evict them."),
            Self::KeyValue => (ServiceKind::Resource(ResourceKind::Kv), None, "Keys and channels that stay until they are deleted or expire."),
            Self::Queue => (ServiceKind::Queue, Some("private"), "Queue of this app alone, which sends and receives."),
            Self::QueueSender => (ServiceKind::Queue, Some("sender"), "Queue this app sends to and another app receives from."),
            Self::QueueReceiver => (ServiceKind::Queue, Some("receiver"), "Queue this app receives from."),
            Self::Stream => (ServiceKind::Resource(ResourceKind::Stream), None, "Event stream this app publishes and subscribes to."),
            Self::Identity => (ServiceKind::Resource(ResourceKind::Identity), None, "Identity provider whose tokens this app verifies."),
            Self::IdentityPublicClient => (ServiceKind::Resource(ResourceKind::Identity), Some("public-client"), "Identity provider that signs users in to this app, which holds no secret."),
            Self::IdentityConfidentialClient => (ServiceKind::Resource(ResourceKind::Identity), Some("confidential-client"), "Identity provider that signs users in to this app."),
            Self::Process => (ServiceKind::Process, None, "Process of another app."),
        }
    }

    const fn kind(self) -> ServiceKind { self.terms().0 }

    #[must_use]
    pub const fn role(self) -> Option<&'static str> { self.terms().1 }

    #[must_use]
    pub const fn description(self) -> &'static str { self.terms().2 }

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
        match property {
            Property::Url if matches!(self.kind().server(), ServiceKind::Resource(ResourceKind::Postgres)) => Some("Direct connection, for session state, `LISTEN` and advisory locks."),
            Property::PoolUrl => Some("Connection through the transaction pool, for request handlers and workers."),
            Property::ReadUrl => Some("Connection of a role that only reads, to the reader endpoint or the primary."),
            Property::Prefix => Some("Start of every key and channel this app can use."),
            Property::Store => Some("Service that holds the messages, such as `postgres`."),
            Property::App => Some("Name of this app, which starts the name of each of its subscriptions."),
            Property::Tls => Some("Whether the server proves its name with a certificate."),
            Property::RequestChecksumCalculation => Some("When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`."),
            Property::Audience => Some("Value the `aud` claim of a token must hold."),
            Property::Scopes => Some("Scopes to request, separated by spaces."),
            _ => None,
        }
    }

    #[must_use]
    pub const fn encoding(self, property: Property) -> Encoding {
        match property {
            Property::Url if matches!(self, Self::Process) => Encoding::Text,
            Property::Password | Property::Url | Property::PoolUrl | Property::ReadUrl | Property::SecretAccessKey | Property::ClientSecret => Encoding::Secret,
            Property::Port => Encoding::Port,
            Property::Tls | Property::ForcePathStyle => Encoding::Flag,
            _ => Encoding::Text,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Encoding {
    Text,
    Secret,
    Port,
    Flag,
    Integer,
}

impl Encoding {
    #[must_use]
    pub const fn is_public(self) -> bool {
        match self {
            Self::Secret => false,
            Self::Text | Self::Port | Self::Flag | Self::Integer => true,
        }
    }
}

impl From<&Setting> for Encoding {
    fn from(value: &Setting) -> Self {
        match value.plain(false) {
            None => Self::Secret,
            Some(SettingValue::Text(_)) => Self::Text,
            Some(SettingValue::Integer(_)) => Self::Integer,
            Some(SettingValue::Boolean(_)) => Self::Flag,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display, derive_more::FromStr)]
#[serde(rename_all = "camelCase")]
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
