use core::{fmt, net::IpAddr, str::FromStr};
use std::collections::BTreeMap;

use itertools::Itertools;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use schemars::JsonSchema;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use url::Url;

use crate::app::App;
use crate::decoding::entries;
use crate::errors::{InvalidValue, Refusal, Site};
use crate::names::{Key, text};
use crate::provider::ProviderName;
use crate::reference::EnvironmentAddress;
use crate::resource::connection::{Attributes, Interface, Location, Property};
use crate::schema::{record, words};
use crate::values::{Content, Expression, Source};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Endpoint of a database, cache, key-value store, bucket or program that runs elsewhere.")]
pub struct ExternalEndpoint {
    #[schemars(description = "Fields of the connection by name. A `url` also supplies the host, port, login, database and TLS it states, and stands in for `poolUrl` and `readUrl`. State \
        `authority` as one or more certificates in PEM. Each program that connects gets them in a file.")]
    #[serde(deserialize_with = "entries")]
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
        field(property).or_else(|| field(interface.attributes(property).derivation.map(|_| interface.facts().address)?))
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
        named "the owner of the data: a team such as `billing`, or an environment such as `shop/production`, with no space at either end",
        r"[^\s\x00-\x1F\x7F/](?:[^\x00-\x1F\x7F/]*[^\s\x00-\x1F\x7F/])?"
    );
}

#[derive(Debug, Clone)]
pub(crate) struct EndpointField<'document> {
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
    pub(crate) fn text<E: From<Refusal>>(&self, read: &impl Fn(&Site, &Source<'document>) -> Result<Option<String>, E>) -> Result<Option<String>, E> {
        let trusted = self.authority.as_ref().map(|authority| match authority.text(read)? {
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
        let Some(stated) = value.text(read)? else { return Ok(None) };
        let Attributes { is_dialed, derivation, .. } = interface.attributes(*property);
        let part = derivation.filter(|_| property != from).map(|derive| Location::new(*interface, &stated).and_then(|location| derive(&location))).transpose();
        let part = part.and_then(|part| match part {
            Some(None) if !property.is_nullable() => Err(format!("names no `{}`", property.member())),
            part => Ok(part.unwrap_or(Some(stated))),
        });
        let Some(text) = part.map_err(|reason| value.at.clone().refuse(format!("{reason}. State `{}` beside it", property.member())))? else { return Ok(None) };
        let url = Url::parse(&text).ok();
        let is_local = is_dialed && is_loopback(url.as_ref().map_or(Some(text.as_str()), Url::host_str).unwrap_or_default());
        let host = computer.as_ref().filter(|_| is_local).map(|computer| read(&value.at, computer)).transpose()?.flatten().filter(|host| !is_loopback(host));
        let moved = host.and_then(|host| match url {
            Some(mut url) => url.set_host(Some(&host)).ok().map(|()| url.into()),
            None => Some(host),
        });
        Ok(Some(moved.unwrap_or(text)))
    }
}

impl fmt::Display for EndpointField<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { property, from, value, .. } = self;
        if property == from { write!(out, "{value}") } else { write!(out, "`{}` of {value}", property.member()) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
