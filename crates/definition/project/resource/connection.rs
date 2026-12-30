use std::collections::BTreeMap;

use heck::{AsUpperCamelCase, ToLowerCamelCase};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;

use crate::errors::grouped;
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{DOTNET_MEMBERS, Key, VariableName};
use crate::reference::Kind;
use crate::resource::queue::Queue;
use crate::resource::{Identity, Request};
use crate::schema::{Annotation, Outputs};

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
    pub(crate) fn new(key: &Key, request: &'app Request, client: Client) -> Self {
        let (interface, variable) = (Interface::new(request, client), VariableName::from(key));
        let fields = interface
            .properties()
            .iter()
            .filter_map(|&property| {
                let encoding = interface.encoding(property);
                (encoding.is_public() || client == Client::Confidential).then(|| Field { property, variable: variable.suffixed(property), encoding })
            })
            .collect();
        Self { kind: interface.kind(), interface, variable, fields, request }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Client {
    Public,
    Confidential,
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
    Endpoint,
}

impl Interface {
    #[must_use]
    pub fn outputs() -> Annotation<'static> {
        let requested = Self::VARIANTS.iter().filter_map(|interface| {
            let builder = interface.request_word().unwrap_or_else(|| interface.kind().to_string());
            Some(((builder, interface.segment()?), interface.properties().iter().map(|&property| (property, interface.encoding(property))).collect_vec()))
        });
        let declared = DECLARED.iter().map(|&(kind, fields)| ((kind.to_string(), kind), fields.to_vec()));
        let outputs = grouped::<_, _, BTreeMap<_, _>>(requested.chain(declared).map(|(producer, fields)| (producer, fields.into_iter().map(|(property, encoding)| (property.member(), encoding)))));
        Annotation::Outputs(outputs.into_iter().map(|((builder, segment), fields)| (builder, Outputs { segment: segment.to_string(), fields })).collect())
    }

    pub(crate) const fn segment(self) -> Option<Kind> {
        match self {
            Self::RelationalDatabase => Some(Kind::Database),
            Self::ObjectStorage => Some(Kind::Bucket),
            Self::Cache => Some(Kind::Cache),
            Self::KeyValue => Some(Kind::Kv),
            Self::Queue | Self::QueueSender | Self::QueueReceiver => Some(Kind::Queue),
            Self::Stream => Some(Kind::Stream),
            Self::Identity | Self::IdentityPublicClient | Self::IdentityConfidentialClient => Some(Kind::Identity),
            Self::Process | Self::Endpoint => None,
        }
    }

    const fn new(request: &Request, client: Client) -> Self {
        match (request, client) {
            (Request::Postgres(_), _) => Self::RelationalDatabase,
            (Request::Bucket(_), _) => Self::ObjectStorage,
            (Request::Cache(_), _) => Self::Cache,
            (Request::Kv(_), _) => Self::KeyValue,
            (Request::Queue(Queue { name: None, .. }), _) => Self::Queue,
            (Request::Queue(_), _) => Self::QueueSender,
            (Request::Receive(_), _) => Self::QueueReceiver,
            (Request::Stream(_), _) => Self::Stream,
            (Request::Identity(Identity { callback: None }), _) => Self::Identity,
            (Request::Identity(_), Client::Public) => Self::IdentityPublicClient,
            (Request::Identity(_), Client::Confidential) => Self::IdentityConfidentialClient,
            (Request::Process(_), _) => Self::Process,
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
            Self::Endpoint => (ServiceKind::Process, None, "Process of an app that runs for a test."),
        }
    }

    #[must_use]
    pub const fn kind(self) -> ServiceKind { self.terms().0 }

    #[must_use]
    pub const fn role(self) -> Option<&'static str> { self.terms().1 }

    #[must_use]
    pub fn request_word(self) -> Option<String> {
        match self {
            Self::RelationalDatabase | Self::ObjectStorage | Self::Cache | Self::KeyValue | Self::Queue | Self::Stream => Some(self.kind().to_string()),
            Self::QueueReceiver => Some("receive".to_owned()),
            Self::QueueSender | Self::Identity | Self::IdentityPublicClient | Self::IdentityConfidentialClient | Self::Process | Self::Endpoint => None,
        }
    }

    #[must_use]
    pub const fn leased(self) -> Self {
        match self {
            Self::Queue | Self::QueueSender | Self::QueueReceiver => Self::Queue,
            Self::RelationalDatabase
            | Self::ObjectStorage
            | Self::Cache
            | Self::KeyValue
            | Self::Stream
            | Self::Identity
            | Self::IdentityPublicClient
            | Self::IdentityConfidentialClient
            | Self::Process
            | Self::Endpoint => self,
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str { self.terms().2 }

    #[must_use]
    pub const fn capabilities(self) -> &'static [Capability] {
        match self {
            Self::Queue => &[Capability::Sender, Capability::Receiver],
            Self::QueueSender => &[Capability::Sender],
            Self::QueueReceiver => &[Capability::Receiver],
            Self::Stream => &[Capability::Sender, Capability::Subscriber],
            Self::RelationalDatabase
            | Self::ObjectStorage
            | Self::Cache
            | Self::KeyValue
            | Self::Identity
            | Self::IdentityPublicClient
            | Self::IdentityConfidentialClient
            | Self::Process
            | Self::Endpoint => &[],
        }
    }

    #[must_use]
    pub const fn properties(self) -> &'static [Property] {
        use Property::{
            AccessKeyId, App, Audience, Authority, Bucket, Callback, ClientId, ClientSecret, Database, DiscoveryUrl, Endpoint, ForcePathStyle, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port,
            Prefix, PublicUrl, ReadUrl, Region, RequestChecksumCalculation, Scopes, SecretAccessKey, Store, Tls, Url, User,
        };
        match self {
            Self::RelationalDatabase => &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls, Authority],
            Self::ObjectStorage => &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls, Authority, ForcePathStyle, RequestChecksumCalculation],
            Self::Cache | Self::KeyValue => &[Host, Port, User, Password, Prefix, Url, Tls, Authority],
            Self::Queue | Self::QueueSender | Self::QueueReceiver => &[Store, Url, PoolUrl, Name, Tls],
            Self::Stream => &[Store, Url, PoolUrl, Name, App, Tls],
            Self::Identity => &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls],
            Self::IdentityPublicClient => &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls, ClientId, Callback],
            Self::IdentityConfidentialClient => &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls, ClientId, ClientSecret, Callback, Scopes],
            Self::Process => &[Host, Port, Url, Tls, Authority],
            Self::Endpoint => &[Host, Port, Url, Tls, Authority, PublicUrl],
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
            Property::Authority => Some("File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."),
            Property::RequestChecksumCalculation => Some("When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`."),
            Property::Audience => Some("Value the `aud` claim of a token must hold."),
            Property::Scopes => Some("Scopes to request, separated by spaces."),
            Property::PublicUrl if matches!(self, Self::Endpoint) => Some("Address with a host name of its own, which keeps its cookies apart from those of another lease."),
            Property::PublicUrl => Some("Origin of the public route that reaches it, or its local address on the development computer."),
            _ => None,
        }
    }

    pub(crate) const fn names_authority(self, property: Property) -> bool {
        match property {
            Property::Authority => true,
            Property::Url | Property::PoolUrl | Property::ReadUrl | Property::Tls => matches!(self, Self::RelationalDatabase),
            _ => false,
        }
    }

    #[must_use]
    pub const fn encoding(self, property: Property) -> Encoding {
        match property {
            Property::Url if matches!(self, Self::Process | Self::Endpoint) => Encoding::Text,
            Property::Password | Property::Url | Property::PoolUrl | Property::ReadUrl | Property::SecretAccessKey | Property::ClientSecret => Encoding::Secret,
            Property::Port => Encoding::Port,
            Property::Tls | Property::ForcePathStyle => Encoding::Flag,
            _ => Encoding::Text,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::VariantArray, derive_more::Display)]
pub enum Capability {
    Sender,
    Receiver,
    Subscriber,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Encoding {
    #[display("text")]
    Text,
    #[display("private text")]
    Secret,
    #[display("a port")]
    Port,
    #[display("a boolean")]
    Flag,
    #[display("a whole number")]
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

    pub(crate) const fn shared(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Text, Self::Text) => Some(Self::Text),
            (Self::Secret, Self::Secret | Self::Text) | (Self::Text, Self::Secret) => Some(Self::Secret),
            (Self::Port, Self::Port) => Some(Self::Port),
            (Self::Integer, Self::Integer | Self::Port) | (Self::Port, Self::Integer) => Some(Self::Integer),
            (Self::Flag, Self::Flag) => Some(Self::Flag),
            (Self::Text | Self::Secret, Self::Port | Self::Integer | Self::Flag) | (Self::Port | Self::Integer, Self::Text | Self::Secret | Self::Flag) | (Self::Flag, _) => None,
        }
    }

    pub(crate) fn of(producer: Kind, property: Property) -> Option<Self> {
        let requested = Interface::VARIANTS.iter().filter(|interface| interface.segment() == Some(producer)).find(|interface| interface.properties().contains(&property));
        let declared = DECLARED.iter().filter(|(kind, _)| *kind == producer).flat_map(|(_, fields)| fields.iter());
        requested.map(|interface| interface.encoding(property)).or_else(|| declared.copied().find_map(|(held, encoding)| (held == property).then_some(encoding)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display, derive_more::FromStr, crate::Rewrite)]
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
    Authority,
    Issuer,
    DiscoveryUrl,
    JwksUrl,
    Audience,
    ClientId,
    ClientSecret,
    Callback,
    Scopes,
    PublicUrl,
    Value,
}

impl Property {
    #[must_use]
    pub const fn is_nullable(self) -> bool { matches!(self, Self::Authority) }

    #[must_use]
    pub fn member(self) -> String { self.to_string().to_lower_camel_case() }
}

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: &[(Property, Encoding)] = &[(Property::Host, Encoding::Text), (Property::Port, Encoding::Port), (Property::Url, Encoding::Text), (Property::PublicUrl, Encoding::Text)];

pub const DECLARED: &[(Kind, &[(Property, Encoding)])] = &[
    (Kind::Container, ENDPOINT),
    (Kind::Machine, &[(Property::Host, Encoding::Text)]),
    (Kind::Process, ENDPOINT),
    (Kind::Route, &[(Property::Host, Encoding::Text), (Property::Url, Encoding::Text)]),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Key {
    #[must_use]
    pub fn is_dotnet_member(&self) -> bool {
        const GENERATED: &[&str] = &["Load", "ResourceValues", "Resources"];
        let name = AsUpperCamelCase::<&str>(self.as_ref()).to_string();
        [DOTNET_MEMBERS, GENERATED].iter().any(|members| members.contains(&name.as_str())) || Interface::VARIANTS.iter().any(|interface| name == format!("{interface}Connection"))
    }

    #[must_use]
    pub fn is_javascript_member(&self) -> bool {
        const MEMBERS: &[&str] = &["constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable", "toJSON", "toLocaleString", "toString", "valueOf"];
        MEMBERS.contains(&self.as_ref())
    }
}
