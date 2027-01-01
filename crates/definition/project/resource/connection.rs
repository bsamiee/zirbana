use core::num::NonZero;
use std::collections::BTreeMap;

use heck::ToLowerCamelCase;
use itertools::Itertools;
use percent_encoding::percent_decode_str;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use url::Url;

use crate::app::App;
use crate::errors::{Site, grouped};
use crate::hosting::{ResourceKind, ServiceKind};
use crate::names::{Key, VariableName};
use crate::reference::{Address, Kind, ResourceOptions, Segment};
use crate::resource::bucket::Bucket;
use crate::resource::postgres::Postgres;
use crate::resource::queue::{Queue, Receive, Received};
use crate::resource::stream::Stream;
use crate::resource::{Identity, Request};
use crate::schema::{Annotation, Outputs};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Connection<'app> {
    pub app: &'app App,
    pub key: &'app Key,
    pub request: &'app Request,
}

impl Connection<'_> {
    pub fn is_queue(self) -> bool { ServiceKind::from(self.request) == ServiceKind::Queue }
    pub fn sends(self) -> bool { self.request.capabilities() == [Capability::Sender] }
    pub fn receives(self) -> bool { self.request.capabilities().contains(&Capability::Receiver) }

    pub fn address(self) -> Address {
        match self.request {
            Request::Bucket(Bucket { name: Some(name), .. }) => Segment::Bucket(name.into()).into(),
            Request::Queue(Queue { name: Some(name), .. }) | Request::Receive(Receive { queue: Received { name, .. }, .. }) => Segment::Queue(name.into()).into(),
            Request::Process(reference) => reference.into(),
            request => Address::from(&self.app.id).join(request.segment(self.key)),
        }
    }

    pub fn owner(self) -> Address { if self.is_queue() { Address::from(&self.app.id).child(Segment::Queue(self.key.into())) } else { self.address() } }
    pub fn principal(self) -> Address { self.database().filter(|_| self.is_queue()).map_or_else(|| self.owner(), Self::address) }
    pub fn source(self) -> Address { self.database().filter(|_| self.sends()).unwrap_or(self).address() }
    pub fn database(self) -> Option<Self> { self.message_database().ok()? }

    pub fn interface(self) -> Interface {
        match (Interface::from(self.request), self.app.source.audience()) {
            (Interface::IdentityConfidentialClient, Audience::Browser) => Interface::IdentityPublicClient,
            (interface, Audience::Browser | Audience::Server) => interface,
        }
    }

    pub fn fields(self) -> impl Iterator<Item = Field> {
        let variable = VariableName::from(self.key);
        let fields = self.app.source.audience().fields(self.interface());
        fields.map(move |(property, Attributes { encoding, .. })| Field { property, variable: variable.suffixed(property), encoding })
    }

    pub fn fixture(self) -> Request {
        let stored = || self.database().map(|database| database.key.clone());
        match self.request.clone().managed(ResourceOptions { .. }) {
            Request::Postgres(postgres) => Postgres { structure: self.app.structure(&postgres), queries: None, copies: None, ..postgres }.into(),
            Request::Queue(queue) => Queue { database: stored(), ..queue }.into(),
            Request::Receive(receive) => Receive { database: stored(), ..receive }.into(),
            Request::Stream(stream) => Stream { database: stored(), ..stream }.into(),
            request @ (Request::Bucket(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_)) => request,
        }
    }

    pub(crate) fn site(self) -> Site { Site::from(&self.app.id).keys(&["resources", self.key.as_ref()]) }

    pub(crate) fn message_database(self) -> Result<Option<Self>, String> {
        let databases = self.app.connections().filter(|connection| matches!(connection.request, Request::Postgres(_))).collect_vec();
        match (self.request.messages().map(|(_, stated)| stated), databases.as_slice()) {
            (Some(Some(stated)), _) =>
                databases.iter().find(|database| database.key == stated).map(|&database| Some(database)).ok_or_else(|| format!("`{}` has no PostgreSQL request `{stated}`", self.app.id)),
            (Some(None), &[only]) => Ok(Some(only)),
            (Some(None), several @ [_, _, ..]) if !matches!(self.request, Request::Stream(_)) =>
                Err(format!("the app has more than one database. State {}", several.iter().map(|database| format!("`{}`", database.key)).join(" or "))),
            (Some(None) | None, _) => Ok(None),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    Browser,
    Server,
}

impl Audience {
    pub const fn capabilities(self, interface: Interface) -> &'static [Capability] {
        match self {
            Self::Browser => &[],
            Self::Server => interface.capabilities(),
        }
    }

    pub fn fields(self, interface: Interface) -> impl Iterator<Item = (Property, Attributes)> {
        let fields = interface.properties().iter().map(move |&property| (property, interface.attributes(property)));
        fields.filter(move |(_, attributes)| self == Self::Server || attributes.encoding.is_public())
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
    Endpoint,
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

    pub const fn kind(self) -> ServiceKind { self.facts().kind }
    pub const fn role(self) -> Option<&'static str> { self.facts().role }
    pub const fn leased(self) -> Self { if matches!(self, Self::QueueSender | Self::QueueReceiver) { Self::Queue } else { self } }
    pub const fn description(self) -> &'static str { self.facts().description }
    pub const fn capabilities(self) -> &'static [Capability] { self.facts().capabilities }
    pub const fn properties(self) -> &'static [Property] { self.facts().properties }

    pub fn request_word(self) -> Option<String> {
        match self {
            Self::RelationalDatabase | Self::ObjectStorage | Self::Cache | Self::KeyValue | Self::Queue | Self::Stream => Some(self.kind().to_string()),
            Self::QueueReceiver => Some("receive".to_owned()),
            Self::QueueSender | Self::Identity | Self::IdentityPublicClient | Self::IdentityConfidentialClient | Self::Process | Self::Endpoint => None,
        }
    }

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

    pub(crate) fn segment(self) -> Option<Kind> { self.facts().segment.map(|(kind, _)| kind) }
    pub(crate) fn of(kind: Kind) -> Option<Self> { Self::VARIANTS.iter().copied().find(|interface| interface.segment() == Some(kind)) }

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
}

impl From<&Request> for Interface {
    fn from(value: &Request) -> Self {
        match value {
            Request::Postgres(_) => Self::RelationalDatabase,
            Request::Bucket(_) => Self::ObjectStorage,
            Request::Cache(_) => Self::Cache,
            Request::Kv(_) => Self::KeyValue,
            Request::Queue(Queue { name: None, .. }) => Self::Queue,
            Request::Queue(_) => Self::QueueSender,
            Request::Receive(_) => Self::QueueReceiver,
            Request::Stream(_) => Self::Stream,
            Request::Identity(Identity { callback: None }) => Self::Identity,
            Request::Identity(_) => Self::IdentityConfidentialClient,
            Request::Process(_) => Self::Process,
        }
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn offered() -> impl Iterator<Item = (Kind, Interface, &'static [Property])> {
    const DECLARED: &[(Kind, &[Property])] = &[
        (Kind::Container, &[Property::Host, Property::Port, Property::Url, Property::PublicUrl]),
        (Kind::Machine, &[Property::Host]),
        (Kind::Process, &[Property::Host, Property::Port, Property::Url, Property::PublicUrl]),
        (Kind::Route, &[Property::Host, Property::Url]),
    ];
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
