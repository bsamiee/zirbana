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

pub(crate) struct Facts {
    kind: ServiceKind,
    segment: Option<Kind> = None,
    role: Option<&'static str> = None,
    description: &'static str,
    capabilities: &'static [Capability] = &[],
    properties: &'static [Property],
    pub(crate) address: Property = Property::Url,
    pub(crate) port: Option<u16> = None,
    pub(crate) user: Option<&'static str> = None,
}

impl Interface {
    pub fn outputs() -> Annotation<'static> {
        let requested = Self::VARIANTS.iter().filter_map(|interface| {
            let builder = interface.request_word().unwrap_or_else(|| interface.kind().to_string());
            Some(((builder, interface.segment()?), interface.properties().iter().map(|&property| (property, interface.encoding(property))).collect_vec()))
        });
        let declared = DECLARED.iter().map(|&(kind, fields)| ((kind.to_string(), kind), fields.to_vec()));
        let outputs = grouped::<_, _, BTreeMap<_, _>>(requested.chain(declared).map(|(producer, fields)| (producer, fields.into_iter().map(|(property, encoding)| (property.member(), encoding)))));
        Annotation::Outputs(outputs.into_iter().map(|((builder, segment), fields)| (builder, Outputs { segment: segment.to_string(), fields })).collect())
    }

    pub(crate) const fn facts(self) -> Facts {
        use Property::{
            AccessKeyId, App, Audience, Authority, Bucket, Callback, ClientId, ClientSecret, Database, DiscoveryUrl, Endpoint, ForcePathStyle, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port,
            Prefix, PublicUrl, ReadUrl, Region, RequestChecksumCalculation, Scopes, SecretAccessKey, Store, Tls, Url, User,
        };
        const KEYS: Facts = Facts {
            kind: ServiceKind::Resource(ResourceKind::Kv),
            segment: Some(Kind::Kv),
            description: "Keys and channels that stay until they are deleted or expire.",
            properties: &[Host, Port, User, Password, Prefix, Url, Tls, Authority],
            port: Some(zirbana_valkey::PORT.get()),
            user: Some("default"),
            ..
        };
        const QUEUE: Facts = Facts {
            kind: ServiceKind::Queue,
            segment: Some(Kind::Queue),
            role: Some("private"),
            description: "Queue of this app alone, which sends and receives.",
            capabilities: &[Capability::Sender, Capability::Receiver],
            properties: &[Store, Url, PoolUrl, Name, Tls],
            ..
        };
        const IDENTITY: Facts = Facts {
            kind: ServiceKind::Resource(ResourceKind::Identity),
            segment: Some(Kind::Identity),
            description: "Identity provider whose tokens this app verifies.",
            properties: &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls],
            address: Issuer,
            ..
        };
        match self {
            Self::RelationalDatabase => Facts {
                kind: ServiceKind::Resource(ResourceKind::Postgres),
                segment: Some(Kind::Database),
                description: "PostgreSQL database.",
                properties: &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls, Authority],
                port: Some(zirbana_postgres::installation::PORT.get()),
                ..
            },
            Self::ObjectStorage => Facts {
                kind: ServiceKind::Resource(ResourceKind::Bucket),
                segment: Some(Kind::Bucket),
                description: "Bucket behind the S3 API.",
                properties: &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls, Authority, ForcePathStyle, RequestChecksumCalculation],
                address: Endpoint,
                ..
            },
            Self::Cache => Facts { kind: ServiceKind::Resource(ResourceKind::Cache), segment: Some(Kind::Cache), description: "Keys and channels of a cache, which can evict them.", ..KEYS },
            Self::KeyValue => KEYS,
            Self::Queue => QUEUE,
            Self::QueueSender => Facts { role: Some("sender"), description: "Queue this app sends to and another app receives from.", capabilities: &[Capability::Sender], ..QUEUE },
            Self::QueueReceiver => Facts { role: Some("receiver"), description: "Queue this app receives from.", capabilities: &[Capability::Receiver], ..QUEUE },
            Self::Stream => Facts {
                kind: ServiceKind::Resource(ResourceKind::Stream),
                segment: Some(Kind::Stream),
                description: "Event stream this app publishes and subscribes to.",
                capabilities: &[Capability::Sender, Capability::Subscriber],
                properties: &[Store, Url, PoolUrl, Name, App, Tls],
                ..
            },
            Self::Identity => IDENTITY,
            Self::IdentityPublicClient => Facts {
                role: Some("public-client"),
                description: "Identity provider that signs users in to this app, which holds no secret.",
                properties: &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls, ClientId, Callback],
                ..IDENTITY
            },
            Self::IdentityConfidentialClient => Facts {
                role: Some("confidential-client"),
                description: "Identity provider that signs users in to this app.",
                properties: &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls, ClientId, ClientSecret, Callback, Scopes],
                ..IDENTITY
            },
            Self::Process => Facts { kind: ServiceKind::Process, description: "Process of another app.", properties: &[Host, Port, Url, Tls, Authority], .. },
            Self::Endpoint => Facts { kind: ServiceKind::Process, description: "Process of an app that runs for a test.", properties: &[Host, Port, Url, Tls, Authority, PublicUrl], .. },
        }
    }

    pub(crate) const fn segment(self) -> Option<Kind> { self.facts().segment }

    pub(super) const fn new(request: &Request, client: Client) -> Self {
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

    pub const fn kind(self) -> ServiceKind { self.facts().kind }

    pub const fn role(self) -> Option<&'static str> { self.facts().role }

    pub fn request_word(self) -> Option<String> {
        match self {
            Self::RelationalDatabase | Self::ObjectStorage | Self::Cache | Self::KeyValue | Self::Queue | Self::Stream => Some(self.kind().to_string()),
            Self::QueueReceiver => Some("receive".to_owned()),
            Self::QueueSender | Self::Identity | Self::IdentityPublicClient | Self::IdentityConfidentialClient | Self::Process | Self::Endpoint => None,
        }
    }

    pub const fn leased(self) -> Self { if matches!(self, Self::QueueSender | Self::QueueReceiver) { Self::Queue } else { self } }

    pub const fn description(self) -> &'static str { self.facts().description }

    pub const fn capabilities(self) -> &'static [Capability] { self.facts().capabilities }

    pub const fn properties(self) -> &'static [Property] { self.facts().properties }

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
    pub const fn is_nullable(self) -> bool { matches!(self, Self::Authority) }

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
    pub fn is_dotnet_member(&self) -> bool {
        const GENERATED: &[&str] = &["Load", "ResourceValues", "Resources"];
        let name = AsUpperCamelCase::<&str>(self.as_ref()).to_string();
        [DOTNET_MEMBERS, GENERATED].iter().any(|members| members.contains(&name.as_str())) || Interface::VARIANTS.iter().any(|interface| name == format!("{interface}Connection"))
    }

    pub fn is_javascript_member(&self) -> bool {
        const MEMBERS: &[&str] = &["constructor", "hasOwnProperty", "isPrototypeOf", "propertyIsEnumerable", "toJSON", "toLocaleString", "toString", "valueOf"];
        MEMBERS.contains(&self.as_ref())
    }
}
