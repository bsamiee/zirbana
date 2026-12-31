use core::{fmt, net::IpAddr, num::NonZero, str::FromStr};
use std::collections::BTreeMap;

use itertools::Itertools;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use schemars::JsonSchema;
use serde::de::{Deserialize, Deserializer, IntoDeserializer};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::app::App;
use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::{Key, text};
use crate::provider::ProviderName;
use crate::reference::EnvironmentAddress;
use crate::resource::connection::{Encoding, Interface, Property};
use crate::schema::{record, words};
use crate::values::{Content, Expression, Source};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere.")]
pub struct ExternalEndpoint {
    #[schemars(description = "Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State \
        `authority` as one or more certificates in PEM. Each program that connects gets them in a file.")]
    #[serde(deserialize_with = "fields")]
    pub fields: BTreeMap<Property, Expression>,
    #[schemars(description = "Who owns the data there.")]
    pub owner: DataOwner,
    #[schemars(description = "What the engine may change in the database. The default `read` changes nothing there. `reconcile` brings the declared structure, extensions and settings to it with \
        the login of this endpoint.")]
    pub schema: SchemaAuthority = SchemaAuthority::Read,
    #[schemars(description = "Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one.")]
    pub account: Option<ProviderName> = None,
}

impl ExternalEndpoint {
    pub(crate) fn supply(&self, interface: Interface, property: Property) -> Option<(Property, &Expression)> {
        let field = |held: Property| self.fields.get(&held).map(|value| (held, value));
        field(property).or_else(|| field(DERIVED.iter().find(|(held, _)| *held == property).map(|_| interface.facts().address)?))
    }
}

#[words]
pub enum SchemaAuthority {
    #[schemars(description = "Leave the database as it is. Neither the app's declared structure nor its release and seed tasks run against it.")]
    Read,
    #[schemars(
        description = "Apply the app's declared structure, extensions and settings with the login of the endpoint, and run its release tasks. Seeds do not run, and what nobody declared stays."
    )]
    Reconcile,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, derive_more::From, crate::Rewrite)]
#[schemars(with = "String", description = "Owner of data elsewhere: an environment as `<backend>/<environment>`, or a team by its name, such as `billing`.")]
pub enum DataOwner {
    Environment(EnvironmentAddress),
    Team(TeamName),
}

impl FromStr for DataOwner {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, Self::Err> { if text.contains('/') { text.parse().map(Self::Environment) } else { text.parse().map(Self::Team) } }
}

text! {
    TeamName(
        named "the owner of the data: an environment such as `shop/production`, or a team such as `billing`, with no space at either end",
        r"[^\s\x00-\x1F\x7F/](?:[^\x00-\x1F\x7F/]*[^\s\x00-\x1F\x7F/])?"
    );
}

crate::Rewrite! { TeamName }

#[derive(Debug, Clone)]
pub struct EndpointField<'document> {
    pub(crate) interface: Interface,
    pub(crate) property: Property,
    pub(crate) from: Property,
    pub(crate) value: Box<Content<'document>>,
    pub(crate) computer: Option<Source<'document>>,
    pub(crate) authority: Option<Box<EndpointAuthority<'document>>>,
}

#[derive(Debug, Clone)]
pub struct EndpointAuthority<'document> {
    pub app: &'document App,
    pub key: &'document Key,
    pub certificate: Content<'document>,
}

impl<'document> EndpointAuthority<'document> {
    pub fn text<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>) -> Result<Option<String>, E> {
        let text = self.certificate.text(read)?;
        let refused = text.as_deref().and_then(uncertified).map(|reason| self.certificate.at.clone().refuse(reason));
        refused.map_or(Ok(text), |refusal| Err(refusal.into()))
    }
}

impl<'document> EndpointField<'document> {
    pub fn content(&self) -> &Content<'document> { &self.value }

    pub const fn encoding(&self) -> Encoding { self.interface.encoding(self.property) }

    pub fn authority(&self) -> Option<&EndpointAuthority<'document>> { self.authority.as_deref() }

    pub(crate) fn is_public(&self) -> bool { self.value.is_public() && self.authority.as_ref().is_none_or(|authority| authority.certificate.is_public()) }

    pub fn text<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>) -> Result<Option<String>, E> {
        let trusted = self.authority().map(|authority| match authority.text(read)? {
            Some(_) => read(&authority.certificate.at, &Source::Authority(authority.app, authority.key)),
            None => Ok(None),
        });
        match (self.property, trusted.transpose()?.flatten()) {
            (Property::Authority, Some(file)) => Ok(Some(file)),
            (Property::Tls, Some(_)) => Ok(Some(true.to_string())),
            (_, Some(file)) => Ok(self.supplied(read)?.map(|url| trusting(&url, &file))),
            (_, None) => self.supplied(read),
        }
    }

    fn supplied<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>) -> Result<Option<String>, E> {
        let Self { interface, property, from, value, computer, .. } = self;
        let Some(supplied) = value.text(read)? else { return Ok(None) };
        let derivation = DERIVED.iter().find(|(held, _)| held == property && property != from).and_then(|(_, derive)| *derive);
        let text = match derivation.map(|derive| Location::new(*interface, *property, &supplied).and_then(|location| location.derived(derive))) {
            Some(derived) => derived.map_err(|reason| value.at.clone().refuse(format!("{reason}. State `{}` beside it", property.member())))?,
            None => Some(supplied),
        };
        let elsewhere = || computer.as_ref().map(|computer| read(&value.at, computer)).transpose().map(|host| host.flatten().filter(|host| !is_loopback(host)));
        text.map(|text| match property {
            Property::Host if is_loopback(&text) => Ok(elsewhere()?.unwrap_or(text)),
            Property::Url | Property::PoolUrl | Property::ReadUrl | Property::Endpoint | Property::DiscoveryUrl | Property::JwksUrl if let Some(url) = local_url(&text) =>
                Ok(elsewhere()?.and_then(|host| rehosted(url, &host)).unwrap_or(text)),
            _ => Ok(text),
        })
        .transpose()
    }
}

impl fmt::Display for EndpointField<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { property, from, value, .. } = self;
        if property == from { write!(out, "{value}") } else { write!(out, "`{}` of {value}", property.member()) }
    }
}

// --- [DERIVED_FIELDS]

struct Location<'text> {
    text: &'text str,
    url: Url,
    parameters: BTreeMap<String, String>,
    names_several: bool,
    interface: Interface,
    property: Property,
}

impl<'text> Location<'text> {
    fn new(interface: Interface, property: Property, text: &'text str) -> Result<Self, String> {
        let is_relational = interface == Interface::RelationalDatabase;
        let first = first_server(text).filter(|_| is_relational);
        let url = Url::parse(first.as_deref().unwrap_or(text)).map_err(|reason| format!("is no URL of one server ({reason})"))?;
        let pairs = url.query().filter(|_| is_relational).into_iter().flat_map(|query| query.split('&')).filter_map(|pair| pair.split_once('='));
        let parameters = pairs.map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
        Ok(Self { text, url, parameters, names_several: first.is_some(), interface, property })
    }

    fn derived(&self, derive: fn(&Location<'_>) -> Result<Option<String>, String>) -> Result<Option<String>, String> {
        let text = derive(self)?;
        if text.is_some() || self.property.is_nullable() { Ok(text) } else { Err(format!("names no `{}`", self.property.member())) }
    }

    fn read(&self, parameter: &str, component: &str) -> Result<Option<String>, String> {
        let text = self.parameters.get(parameter).map_or(component, String::as_str);
        let decoded = percent_decode_str(text).decode_utf8().map_err(|_| format!("holds a `{}` that is not UTF-8", self.property.member()))?;
        Ok((!decoded.is_empty()).then(|| decoded.into_owned()))
    }

    fn single(&self) -> Result<&Self, String> {
        let is_single = !self.names_several && self.read("host", "")?.is_none_or(|hosts| !hosts.contains(','));
        is_single.then_some(self).ok_or_else(|| "names more than one server".to_owned())
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const DERIVED: &[(Property, Option<fn(&Location<'_>) -> Result<Option<String>, String>>)] = &[
    (Property::PoolUrl, None),
    (Property::ReadUrl, None),
    (Property::Host, Some(|at| at.single()?.read("host", at.url.host_str().unwrap_or_default().trim_matches(['[', ']'])))),
    (
        Property::Port,
        Some(|at| {
            let stated = at.single()?.read("port", &at.url.port_or_known_default().or(at.interface.facts().port).map_or_default(|port| port.to_string()))?;
            let port = stated.map(|port| port.parse::<NonZero<u16>>().map_err(|_| format!("holds a `port` outside 1 to {}", u16::MAX))).transpose()?;
            Ok(port.map(|port| port.to_string()))
        }),
    ),
    (Property::User, Some(login)),
    (Property::Password, Some(|at| at.read("password", at.url.password().unwrap_or_default()).map(|password| Some(password.unwrap_or_default())))),
    (Property::Database, Some(|at| at.read("dbname", at.url.path().trim_start_matches('/'))?.map_or_else(|| login(at), |database| Ok(Some(database))))),
    (
        Property::Tls,
        Some(|at| {
            let verified = at.parameters.get("sslrootcert").filter(|roots| *roots == "system").map(|_| "verify-full");
            let mode = ["sslmode", "ssl"].into_iter().find_map(|parameter| at.parameters.get(parameter).map(String::as_str)).or(verified).unwrap_or_else(|| at.url.scheme());
            Ok(Some(matches!(mode, "require" | "verify-ca" | "verify-full" | "true" | "https" | "rediss" | "valkeys").to_string()))
        }),
    ),
    (Property::Authority, Some(|at| Ok(at.read("sslrootcert", "")?.filter(|file| file != "system")))),
    (Property::Prefix, Some(|_| Ok(Some(String::new())))),
    (Property::ForcePathStyle, Some(|_| Ok(Some(true.to_string())))),
    (Property::RequestChecksumCalculation, Some(|_| Ok(Some("WHEN_REQUIRED".to_owned())))),
    (Property::DiscoveryUrl, Some(|at| Ok(Some(format!("{}/.well-known/openid-configuration", at.text.trim_end_matches('/')))))),
];

// --- [OPERATIONS] ----------------------------------------------------------------------

fn fields<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<Property, Expression>, D::Error> {
    let stated = BTreeMap::<String, Expression>::deserialize(deserializer)?;
    stated.into_iter().map(|(name, value)| Property::deserialize(name.into_deserializer()).map(|property| (property, value))).collect()
}

fn login(at: &Location<'_>) -> Result<Option<String>, String> { Ok(at.read("user", at.url.username())?.or_else(|| at.interface.facts().user.map(str::to_owned))) }

fn first_server(address: &str) -> Option<String> {
    let (scheme, rest) = address.split_once("://")?;
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (login, hosts) = authority.rsplit_once('@').map_or((None, authority), |(login, hosts)| (Some(login), hosts));
    let (first, _) = hosts.split_once(',')?;
    Some(format!("{scheme}://{}{first}{path}", login.map_or_default(|login| format!("{login}@"))))
}

pub(crate) fn uncertified(text: &str) -> Option<&'static str> {
    (!text.contains("-----BEGIN CERTIFICATE-----")).then_some("holds no certificate in PEM. State the text of the certificate, such as with `secret()`")
}

fn trusting(url: &str, file: &str) -> String {
    const RESERVED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'/').remove(b'_').remove(b'~');
    let (address, query) = url.split_once('?').unwrap_or((url, ""));
    let (tls, stated): (Vec<_>, Vec<_>) = query.split('&').filter(|pair| !pair.is_empty()).partition(|pair| ["sslmode=", "sslrootcert="].iter().any(|name| pair.starts_with(name)));
    let mode = tls.into_iter().find(|pair| *pair == "sslmode=verify-ca").unwrap_or("sslmode=verify-full");
    let file = format!("sslrootcert={}", utf8_percent_encode(file, RESERVED));
    format!("{address}?{}", stated.into_iter().chain([mode, &file]).format("&"))
}

fn is_loopback(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    host.parse::<IpAddr>().map_or_else(|_| host == "localhost" || host.ends_with(".localhost"), |address| address.is_loopback())
}

fn local_url(text: &str) -> Option<Url> { Url::parse(text).ok().filter(|url| url.host_str().is_some_and(is_loopback)) }

fn rehosted(mut url: Url, host: &str) -> Option<String> {
    url.set_host(Some(host)).ok()?;
    Some(url.into())
}
