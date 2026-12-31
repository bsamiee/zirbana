use core::num::NonZero;
use std::collections::BTreeMap;

use heck::ToLowerCamelCase;
use percent_encoding::percent_decode_str;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use url::Url;

use crate::errors::grouped;
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Key, VariableName};
use crate::reference::{Kind, Segment};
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
                let encoding = interface.attributes(property).encoding;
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
    pub(super) segment: Option<(Kind, fn(&Key) -> Segment)> = None,
    role: Option<&'static str> = None,
    description: &'static str,
    capabilities: &'static [Capability] = &[],
    properties: &'static [Property],
    pub(crate) address: Property = Property::Url,
    pub(crate) port: Option<u16> = None,
    pub(crate) user: Option<&'static str> = None,
}

#[derive(Debug, Clone, Copy)]
pub struct Attributes {
    pub encoding: Encoding = Encoding::Text,
    pub description: Option<&'static str> = None,
    pub is_database_url: bool = false,
    pub(crate) is_dialed: bool = false,
    pub(crate) derivation: Option<fn(&Location<'_>) -> Result<Option<String>, String>> = None,
}

impl Interface {
    pub fn outputs() -> Annotation<'static> {
        let outputs = offered().map(|(kind, interface, properties)| {
            let builder = match interface {
                Self::Endpoint => kind.to_string(),
                interface => interface.request_word().unwrap_or_else(|| interface.kind().to_string()),
            };
            ((builder, kind), properties.iter().map(move |&property| (property.member(), interface.attributes(property).encoding)))
        });
        let outputs = grouped::<_, _, BTreeMap<_, _>>(outputs);
        Annotation::Outputs(outputs.into_iter().map(|((builder, segment), fields)| (builder, Outputs { segment: segment.to_string(), fields })).collect())
    }

    pub(crate) const fn facts(self) -> Facts {
        use Property::{
            AccessKeyId, App, Audience, Authority, Bucket, Callback, ClientId, ClientSecret, Database, DiscoveryUrl, Endpoint, ForcePathStyle, Host, Issuer, JwksUrl, Name, Password, PoolUrl, Port,
            Prefix, PublicUrl, ReadUrl, Region, RequestChecksumCalculation, Scopes, SecretAccessKey, Store, Tls, Url, User,
        };
        const KEYS: Facts = Facts {
            kind: ServiceKind::Resource(ResourceKind::Kv),
            segment: Some((Kind::Kv, |key| Segment::Kv(key.clone()))),
            description: "Keys and channels that stay until they are deleted or expire.",
            properties: &[Host, Port, User, Password, Prefix, Url, Tls, Authority],
            port: Some(zirbana_valkey::PORT.get()),
            user: Some("default"),
            ..
        };
        const QUEUE: Facts = Facts {
            kind: ServiceKind::Queue,
            segment: Some((Kind::Queue, |key| Segment::Queue(key.into()))),
            role: Some("private"),
            description: "Queue of this app alone, which sends and receives.",
            capabilities: &[Capability::Sender, Capability::Receiver],
            properties: &[Store, Url, PoolUrl, Name, Tls],
            ..
        };
        const IDENTITY: Facts = Facts {
            kind: ServiceKind::Resource(ResourceKind::Identity),
            segment: Some((Kind::Identity, |key| Segment::Identity(key.clone()))),
            description: "Identity provider whose tokens this app verifies.",
            properties: &[Issuer, DiscoveryUrl, JwksUrl, Audience, Tls],
            address: Issuer,
            ..
        };
        match self {
            Self::RelationalDatabase => Facts {
                kind: ServiceKind::Resource(ResourceKind::Postgres),
                segment: Some((Kind::Database, |key| Segment::Database(key.clone()))),
                description: "PostgreSQL database.",
                properties: &[Host, Port, User, Password, Database, Url, PoolUrl, ReadUrl, Tls, Authority],
                port: Some(zirbana_postgres::installation::PORT.get()),
                ..
            },
            Self::ObjectStorage => Facts {
                kind: ServiceKind::Resource(ResourceKind::Bucket),
                segment: Some((Kind::Bucket, |key| Segment::Bucket(key.into()))),
                description: "Bucket behind the S3 API.",
                properties: &[Endpoint, Region, Bucket, AccessKeyId, SecretAccessKey, Tls, Authority, ForcePathStyle, RequestChecksumCalculation],
                address: Endpoint,
                ..
            },
            Self::Cache => Facts {
                kind: ServiceKind::Resource(ResourceKind::Cache),
                segment: Some((Kind::Cache, |key| Segment::Cache(key.clone()))),
                description: "Keys and channels of a cache, which can evict them.",
                ..KEYS
            },
            Self::KeyValue => KEYS,
            Self::Queue => QUEUE,
            Self::QueueSender => Facts { role: Some("sender"), description: "Queue this app sends to and another app receives from.", capabilities: &[Capability::Sender], ..QUEUE },
            Self::QueueReceiver => Facts { role: Some("receiver"), description: "Queue this app receives from.", capabilities: &[Capability::Receiver], ..QUEUE },
            Self::Stream => Facts {
                kind: ServiceKind::Resource(ResourceKind::Stream),
                segment: Some((Kind::Stream, |key| Segment::Stream(key.clone()))),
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

    pub(crate) fn segment(self) -> Option<Kind> { self.facts().segment.map(|(kind, _)| kind) }

    pub(crate) fn of(kind: Kind) -> Option<Self> { Self::VARIANTS.iter().copied().find(|interface| interface.segment() == Some(kind)) }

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

    pub const fn attributes(self, property: Property) -> Attributes {
        const URL: Attributes = Attributes { encoding: Encoding::Secret, is_dialed: true, .. };
        const DATABASE: Attributes = Attributes { is_database_url: true, derivation: Some(|at| Ok(Some(at.text.to_owned()))), ..URL };
        match property {
            Property::Host => Attributes { is_dialed: true, derivation: Some(|at| at.single()?.read("host", at.url.host_str().unwrap_or_default().trim_matches(['[', ']']))), .. },
            Property::Port => Attributes { encoding: Encoding::Port, derivation: Some(|at| Ok(at.port()?.map(|port| port.to_string()))), .. },
            Property::User => Attributes { derivation: Some(login), .. },
            Property::Password =>
                Attributes { encoding: Encoding::Secret, derivation: Some(|at| at.read("password", at.url.password().unwrap_or_default()).map(|password| Some(password.unwrap_or_default()))), .. },
            Property::Database => Attributes { derivation: Some(|at| at.read("dbname", at.url.path().trim_start_matches('/'))?.map_or_else(|| login(at), |database| Ok(Some(database)))), .. },
            Property::Url if matches!(self.kind(), ServiceKind::Process) => Attributes { encoding: Encoding::Text, ..URL },
            Property::Url if matches!(self.kind().server(), ServiceKind::Resource(ResourceKind::Postgres)) =>
                Attributes { description: Some("Direct connection, for session state, `LISTEN` and advisory locks."), ..DATABASE },
            Property::Url => URL,
            Property::PoolUrl => Attributes { description: Some("Connection through the transaction pool, for request handlers and workers."), ..DATABASE },
            Property::ReadUrl => Attributes { description: Some("Connection of a role that only reads, to the reader endpoint or the primary."), ..DATABASE },
            Property::Endpoint | Property::JwksUrl => Attributes { is_dialed: true, .. },
            Property::DiscoveryUrl => Attributes { is_dialed: true, derivation: Some(|at| Ok(Some(format!("{}/.well-known/openid-configuration", at.text.trim_end_matches('/'))))), .. },
            Property::SecretAccessKey | Property::ClientSecret => Attributes { encoding: Encoding::Secret, .. },
            Property::ForcePathStyle => Attributes { encoding: Encoding::Flag, derivation: Some(|_| Ok(Some(true.to_string()))), .. },
            Property::RequestChecksumCalculation =>
                Attributes { description: Some("When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`."), derivation: Some(|_| Ok(Some("WHEN_REQUIRED".to_owned()))), .. },
            Property::Prefix => Attributes { description: Some("Start of every key and channel this app can use."), derivation: Some(|_| Ok(Some(String::new()))), .. },
            Property::Store => Attributes { description: Some("Service that holds the messages, such as `postgres`."), .. },
            Property::App => Attributes { description: Some("Name of this app, which starts the name of each of its subscriptions."), .. },
            Property::Tls =>
                Attributes { encoding: Encoding::Flag, description: Some("Whether the server proves its name with a certificate."), derivation: Some(|at| Ok(Some(at.has_tls().to_string()))), .. },
            Property::Authority => Attributes {
                description: Some("File of the certificate authority to trust the server by. Absent without TLS, or when the system trusts the certificate."),
                derivation: Some(|at| Ok(at.read("sslrootcert", "")?.filter(|file| file != "system"))),
                ..
            },
            Property::Audience => Attributes { description: Some("Value the `aud` claim of a token must hold."), .. },
            Property::Scopes => Attributes { description: Some("Scopes to request, separated by spaces."), .. },
            Property::PublicUrl => Attributes { description: Some("Address with a host name of its own, which keeps its cookies apart from those of another lease."), .. },
            Property::Region | Property::Bucket | Property::AccessKeyId | Property::Name | Property::Issuer | Property::ClientId | Property::Callback | Property::Value => Attributes { .. },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::VariantArray, derive_more::Display)]
pub enum Capability {
    Sender,
    Receiver,
    Subscriber,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, JsonSchema, derive_more::Display, strum::IntoStaticStr)]
#[serde(rename_all = "camelCase")]
#[strum(serialize_all = "lowercase", const_into_str)]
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
        offered().find(|(kind, _, properties)| *kind == producer && properties.contains(&property)).map(|(_, interface, _)| interface.attributes(property).encoding)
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

// --- [LOCATIONS]

pub(crate) struct Location<'text> {
    text: &'text str,
    url: Url,
    parameters: BTreeMap<String, String>,
    names_several: bool,
    interface: Interface,
}

impl<'text> Location<'text> {
    pub(crate) fn new(interface: Interface, text: &'text str) -> Result<Self, String> {
        let is_relational = interface == Interface::RelationalDatabase;
        let first = first_server(text).filter(|_| is_relational);
        let url = Url::parse(first.as_deref().unwrap_or(text)).map_err(|reason| format!("is no URL of one server ({reason})"))?;
        let pairs = url.query().filter(|_| is_relational).into_iter().flat_map(|query| query.split('&')).filter_map(|pair| pair.split_once('='));
        let parameters = pairs.map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
        Ok(Self { text, url, parameters, names_several: first.is_some(), interface })
    }

    fn read(&self, parameter: &str, component: &str) -> Result<Option<String>, String> {
        let text = self.parameters.get(parameter).map_or(component, String::as_str);
        let decoded = percent_decode_str(text).decode_utf8().map_err(|_| "holds text that is not UTF-8".to_owned())?;
        Ok((!decoded.is_empty()).then(|| decoded.into_owned()))
    }

    fn single(&self) -> Result<&Self, String> {
        let is_single = !self.names_several && self.read("host", "")?.is_none_or(|hosts| !hosts.contains(','));
        is_single.then_some(self).ok_or_else(|| "names more than one server".to_owned())
    }

    fn port(&self) -> Result<Option<NonZero<u16>>, String> {
        let stated = self.single()?.read("port", &self.url.port_or_known_default().or(self.interface.facts().port).map_or_default(|port| port.to_string()))?;
        stated.map(|port| port.parse().map_err(|_| format!("holds a `port` outside 1 to {}", u16::MAX))).transpose()
    }

    fn has_tls(&self) -> bool {
        let verified = self.parameters.get("sslrootcert").filter(|roots| *roots == "system").map(|_| "verify-full");
        let mode = ["sslmode", "ssl"].into_iter().find_map(|parameter| self.parameters.get(parameter).map(String::as_str)).or(verified).unwrap_or_else(|| self.url.scheme());
        matches!(mode, "require" | "verify-ca" | "verify-full" | "true" | "https" | "rediss" | "valkeys")
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const DECLARED: &[(Kind, &[Property])] = &[
    (Kind::Container, &[Property::Host, Property::Port, Property::Url, Property::PublicUrl]),
    (Kind::Machine, &[Property::Host]),
    (Kind::Process, &[Property::Host, Property::Port, Property::Url, Property::PublicUrl]),
    (Kind::Route, &[Property::Host, Property::Url]),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn offered() -> impl Iterator<Item = (Kind, Interface, &'static [Property])> {
    let requested = Interface::VARIANTS.iter().filter_map(|&interface| Some((interface.segment()?, interface, interface.properties())));
    requested.chain(DECLARED.iter().map(|&(kind, properties)| (kind, Interface::Endpoint, properties)))
}

fn login(at: &Location<'_>) -> Result<Option<String>, String> { Ok(at.read("user", at.url.username())?.or_else(|| at.interface.facts().user.map(str::to_owned))) }

fn first_server(address: &str) -> Option<String> {
    let (scheme, rest) = address.split_once("://")?;
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (login, hosts) = authority.rsplit_once('@').map_or((None, authority), |(login, hosts)| (Some(login), hosts));
    let (first, _) = hosts.split_once(',')?;
    Some(format!("{scheme}://{}{first}{path}", login.map_or_default(|login| format!("{login}@"))))
}
