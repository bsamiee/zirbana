use core::{fmt, net::IpAddr, str::FromStr};
use std::collections::BTreeMap;

use itertools::Itertools;
use percent_encoding::percent_decode_str;
use schemars::JsonSchema;
use serde::de::{Deserialize, Deserializer, IntoDeserializer};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::app::App;
use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::{Key, text};
use crate::program::{Assignment, Destination};
use crate::provider::ProviderName;
use crate::reference::EnvironmentAddress;
use crate::resource::connection::{Encoding, Interface, Property};
use crate::schema::{record, words};
use crate::values::{Content, Evaluation, Expression, Source};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere.")]
pub struct ExternalEndpoint {
    #[schemars(description = "Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`.")]
    #[serde(deserialize_with = "fields")]
    pub fields: BTreeMap<Property, Expression>,
    #[schemars(description = "Who owns the data there.")]
    pub owner: DataOwner,
    #[schemars(description = "What the engine may change in the database. The default `read` changes nothing there, and `reconcile` is refused so far.")]
    pub schema: SchemaAuthority = SchemaAuthority::Read,
    #[schemars(description = "Supplier account the endpoint is expected in. `up` refuses a database server it finds in another one.")]
    pub account: Option<ProviderName> = None,
}

impl ExternalEndpoint {
    pub(crate) fn supply(&self, interface: Interface, property: Property) -> Option<(Property, &Expression)> {
        let field = |held: Property| self.fields.get(&held).map(|value| (held, value));
        field(property).or_else(|| field(source(interface, property)?))
    }

    pub(super) fn check<'document>(&'document self, evaluation: &Evaluation<'document>, at: &Site, (app, key): (&'document App, &'document Key), interface: Interface) -> Vec<Refusal> {
        let root = at.keys(&["endpoint", "fields"]);
        let unfit = self.fields.iter().flat_map(|(property, value)| {
            let field = root.key(&property.member());
            let content = evaluation.content(Assignment { at: field.clone(), destination: Destination::Connection(app, key, *property), value }, &[(app.id.name(), key)]).ok();
            match (interface.properties().contains(property), content) {
                (false, _) => vec![field.refuse(format!("`{key}` has no such field"))],
                (true, Err(refusals)) => refusals.into_iter().collect(),
                (true, Ok(content)) => content.fits(interface.encoding(*property)).err().map(|reason| field.refuse(reason)).into_iter().collect(),
            }
        });
        let missing = interface.properties().iter().filter(|property| self.supply(interface, **property).is_none()).map(|property| format!("`{}`", property.member())).collect_vec();
        let missing = (!missing.is_empty()).then(|| root.clone().refuse(format!("leaves out {} of `{key}`", missing.iter().join(", "))));
        unfit.chain(missing).collect()
    }
}

#[words(Default)]
pub enum SchemaAuthority {
    #[default]
    #[schemars(description = "Leave the database as it is. Neither the app's declared structure nor its release and seed tasks run against it.")]
    Read,
    #[schemars(description = "Apply the app's declared structure, extensions and settings, and run its release tasks. Refused so far.")]
    Reconcile,
}

#[derive(Debug, Clone, PartialEq, Eq, DeserializeFromStr, SerializeDisplay, JsonSchema, derive_more::Display, derive_more::From)]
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

// --- [FIELDS]

#[derive(Debug, Clone)]
pub struct EndpointField<'document> {
    pub(crate) interface: Interface,
    pub(crate) property: Property,
    pub(crate) from: Property,
    pub(crate) value: Box<Content<'document>>,
    pub(crate) computer: Option<Source<'document>>,
}

impl<'document> EndpointField<'document> {
    #[must_use]
    pub fn content(&self) -> &Content<'document> { &self.value }

    #[must_use]
    pub const fn encoding(&self) -> Encoding { self.interface.encoding(self.property) }

    pub fn text<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>) -> Result<Option<String>, E> {
        let Self { interface, property, from, value, computer } = self;
        let Some(supplied) = value.text(read)? else { return Ok(None) };
        let text = if property == from || matches!(property, Property::PoolUrl | Property::ReadUrl) {
            Some(supplied)
        } else {
            derived(*interface, *property, &supplied).map_err(|reason| value.at.clone().refuse(format!("{reason}. State `{}` beside it", property.member())))?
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn fields<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<Property, Expression>, D::Error> {
    let stated = BTreeMap::<String, Expression>::deserialize(deserializer)?;
    stated.into_iter().map(|(name, value)| Property::deserialize(name.into_deserializer()).map(|property| (property, value))).collect()
}

fn source(interface: Interface, property: Property) -> Option<Property> {
    use Property::{Authority, Database, DiscoveryUrl, Endpoint, ForcePathStyle, Host, Issuer, Password, PoolUrl, Port, Prefix, ReadUrl, RequestChecksumCalculation, Tls, Url, User};
    let address = match interface {
        Interface::ObjectStorage => Endpoint,
        Interface::Identity | Interface::IdentityPublicClient | Interface::IdentityConfidentialClient => Issuer,
        Interface::RelationalDatabase
        | Interface::Cache
        | Interface::KeyValue
        | Interface::Process
        | Interface::Endpoint
        | Interface::Queue
        | Interface::QueueSender
        | Interface::QueueReceiver
        | Interface::Stream => Url,
    };
    matches!(property, Host | Port | User | Password | Database | PoolUrl | ReadUrl | Tls | Authority | Prefix | ForcePathStyle | RequestChecksumCalculation | DiscoveryUrl).then_some(address)
}

fn derived(interface: Interface, property: Property, address: &str) -> Result<Option<String>, String> {
    let first = (interface == Interface::RelationalDatabase).then(|| first_server(address)).flatten();
    if first.is_some() && matches!(property, Property::Host | Property::Port) {
        return Err("names more than one server".to_owned());
    }
    let url = Url::parse(first.as_deref().unwrap_or(address)).map_err(|reason| format!("is no URL of one server ({reason})"))?;
    let parameters = url.query().filter(|_| interface == Interface::RelationalDatabase).into_iter().flat_map(|query| query.split('&')).filter_map(|pair| pair.split_once('='));
    let parameters = parameters.collect::<BTreeMap<_, _>>();
    let read = |parameter: &str, component: &str| {
        let text = parameters.get(parameter).copied().unwrap_or(component);
        let decoded = percent_decode_str(text).decode_utf8().map_err(|_| format!("holds a `{}` that is not UTF-8", property.member()))?;
        Ok::<_, String>((!decoded.is_empty()).then(|| decoded.into_owned()))
    };
    let (port, user) = match interface {
        Interface::RelationalDatabase => (Some(zirbana_postgres::installation::PORT.get()), None),
        Interface::Cache | Interface::KeyValue => (Some(zirbana_valkey::PORT.get()), Some("default")),
        Interface::ObjectStorage
        | Interface::Queue
        | Interface::QueueSender
        | Interface::QueueReceiver
        | Interface::Stream
        | Interface::Identity
        | Interface::IdentityPublicClient
        | Interface::IdentityConfidentialClient
        | Interface::Process
        | Interface::Endpoint => (None, None),
    };
    let login = || Ok::<_, String>(read("user", url.username())?.or_else(|| user.map(str::to_owned)));
    let text = match property {
        Property::Host => read("host", url.host_str().unwrap_or_default().trim_matches(['[', ']']))?,
        Property::Port => read("port", &url.port_or_known_default().or(port).map_or_default(|port| port.to_string()))?,
        Property::User => login()?,
        Property::Password => read("password", url.password().unwrap_or_default())?.or_else(|| Some(String::new())),
        Property::Database => read("dbname", url.path().trim_start_matches('/'))?.map_or_else(login, |database| Ok(Some(database)))?,
        Property::Tls => {
            let verified = parameters.get("sslrootcert").filter(|roots| **roots == "system").map(|_| "verify-full");
            let mode = ["sslmode", "ssl"].into_iter().find_map(|parameter| parameters.get(parameter).copied()).or(verified).unwrap_or_else(|| url.scheme());
            Some(matches!(mode, "require" | "verify-ca" | "verify-full" | "true" | "https" | "rediss" | "valkeys").to_string())
        }
        Property::Authority => return Ok(read("sslrootcert", "")?.filter(|file| file != "system")),
        Property::Prefix => Some(String::new()),
        Property::ForcePathStyle => Some(true.to_string()),
        Property::RequestChecksumCalculation => Some("WHEN_REQUIRED".to_owned()),
        Property::DiscoveryUrl => Some(format!("{}/.well-known/openid-configuration", address.trim_end_matches('/'))),
        Property::Url
        | Property::PoolUrl
        | Property::ReadUrl
        | Property::PublicUrl
        | Property::Endpoint
        | Property::Region
        | Property::Bucket
        | Property::AccessKeyId
        | Property::SecretAccessKey
        | Property::Store
        | Property::Name
        | Property::App
        | Property::Issuer
        | Property::JwksUrl
        | Property::Audience
        | Property::ClientId
        | Property::ClientSecret
        | Property::Callback
        | Property::Scopes
        | Property::Value => None,
    };
    text.map(Some).ok_or_else(|| format!("names no `{}`", property.member()))
}

fn first_server(address: &str) -> Option<String> {
    let (scheme, rest) = address.split_once("://")?;
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let (login, hosts) = authority.rsplit_once('@').map_or((None, authority), |(login, hosts)| (Some(login), hosts));
    let (first, _) = hosts.split_once(',')?;
    Some(format!("{scheme}://{}{first}{path}", login.map_or_default(|login| format!("{login}@"))))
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
