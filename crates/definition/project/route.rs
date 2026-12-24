use core::fmt;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use email_address::{EmailAddress, Options};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use strum::VariantArray;

use crate::app::App;
use crate::app::process::{HttpPath, optional_route_path};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, repeated};
use crate::names::Domain;
use crate::network::Endpoint;
use crate::provider::{DnsZone, cloudflare};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment, ZoneId};
use crate::schema::{Annotation, builder};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Map a hostname and path to an app process, container, or identity endpoint.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "route", module: "zirbana", positional: vec!["target"] })]
pub struct Route {
    #[schemars(description = "Process, container, or identity endpoint that receives matching requests.")]
    pub target: Target,
    #[schemars(description = "Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity.")]
    pub subdomain: Option<Domain> = None,
    #[schemars(description = "URL path prefix that matches the path and its descendants. Defaults to `/`.")]
    #[schemars(with = "Option<String>")]
    #[serde(default, deserialize_with = "optional_route_path")]
    pub path: Option<HttpPath> = None,
    #[schemars(description = "Time the reverse proxy waits for an upstream response. Omit to use the proxy's default.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "DNS zone override for this route. Defaults to the environment's zone.")]
    pub zone: Option<DnsZone> = None,
    #[serde(default)]
    pub visibility: Visibility = Visibility::Public,
    pub edge: Option<Edge> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hostname {
    pub zone: ZoneId,
    pub subdomain: Option<Domain>,
    pub fqdn: Domain,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, VariantArray, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "lowercase", expecting = "expected a declared process or container, or `identity`")]
#[schemars(inline)]
pub enum Target {
    #[display("`identity`")]
    Identity,
    #[serde(untagged)]
    #[display("`{_0}`")]
    Declared(#[schemars(transform = Annotation::Reference(vec!["process", "container"]))] Address),
}

// --- [EDGE]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[serde(deny_unknown_fields)]
pub enum Edge {
    #[serde(rename = "cloudflare.tunnel")]
    #[schemars(transform = builder(&[]))]
    #[display("Cloudflare Tunnel{}", if _0.cache { " with caching" } else { "" })]
    Tunnel(cloudflare::Tunnel),
}

// --- [INGRESS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "ingress", module: "zirbana", positional: vec!["machine"] })]
pub struct Ingress {
    #[schemars(description = "The machine holding the stable route endpoint.")]
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses.")]
    #[serde(default)]
    pub addresses: Vec<IpAddr>,
    #[schemars(description = "Time to live for managed DNS records, in seconds.")]
    pub ttl: Option<NonZero<u32>>,
    pub certificates: Option<Acme>,
}

impl Ingress {
    pub const HTTP_PORT: u16 = 80;
    pub const HTTPS_PORT: u16 = 443;
}

impl fmt::Display for Ingress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, addresses, ttl, certificates } = self;
        write!(f, "{machine}")?;
        if !addresses.is_empty() {
            write!(f, " at {}", addresses.iter().format(", "))?;
        }
        ttl.iter().try_for_each(|ttl| write!(f, " with DNS TTL {ttl}s"))?;
        certificates.iter().try_for_each(|Acme { email, directory }| {
            write!(f, " with ACME for {email}")?;
            directory.iter().try_for_each(|directory| write!(f, " via {directory}"))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "acme", module: "zirbana", positional: vec!["email"] })]
pub struct Acme {
    #[schemars(description = "Contact address for the ACME account.")]
    #[serde(deserialize_with = "contact_address", serialize_with = "serde_with::As::<serde_with::DisplayFromStr>::serialize")]
    #[schemars(with = "String")]
    pub email: EmailAddress,
    #[schemars(description = "The ACME directory URL. Omit it to use the ingress provider's default.")]
    pub directory: Option<Endpoint>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn hosts(root: &Site, environment: &Environment) -> impl Iterator<Item = ((Visibility, Domain), Site)> + use<> {
    let routes = root.key("routes");
    let answered = environment.routes.iter().enumerate().filter_map(move |(index, route)| Some(((route.visibility, environment.route_address(route).ok()??.fqdn), routes.index(index))));
    answered.rev().collect::<BTreeMap<_, _>>().into_iter()
}

pub(crate) fn check(root: &Site, environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let list = root.key("routes");
    let rows = environment.routes.iter().enumerate().map(|(index, route)| (list.index(index), route, environment.route_address(route))).collect_vec();
    let unported = |target: &Target| {
        let Target::Declared(address) = target else { return None };
        match address.segments() {
            [Segment::App(_), Segment::Process(_)] =>
                match ProcessReference::try_from(address).map_err(|invalid| invalid.to_string()).and_then(|reference| environment.process(declared, &reference)) {
                    Ok(Some((app, process))) if app.serving_port(process).is_none() => Some(format!("`{address}` listens on no port")),
                    Ok(_) => None,
                    Err(reason) => Some(reason),
                },
            [Segment::Container(name)] => match environment.containers.iter().filter(|container| container.id.name() == name).at_most_one() {
                Ok(None) => Some(format!("`{}` holds no `{address}`", environment.id)),
                Ok(Some(container)) if container.port.is_none() => Some(format!("`{address}` states no `port`")),
                Ok(Some(_)) | Err(_) => None,
            },
            _ => Some(format!("a route reaches a process, a container or `identity`, and `{address}` is none of them")),
        }
    };
    let refused = rows.iter().flat_map(|(at, route, address)| {
        let public = route.visibility == Visibility::Public && matches!(environment.route_zone(route), Some(DnsZone::Cloudflare(_)));
        let named = match address {
            Ok(Some(_)) => None,
            Ok(None) => Some(at.key("zone").refuse(format!("`{}` states no `zone` to answer under", environment.id))),
            Err(invalid) => Some(at.key("subdomain").refuse(invalid.to_string())),
        };
        let edge = (route.edge.is_some() && !public).then(|| at.key("edge").refuse("a tunnel needs a public route in a Cloudflare zone"));
        let query = route.path.as_ref().is_some_and(HttpPath::has_query).then(|| at.key("path").refuse("a route path holds no query string"));
        let zone = route.zone.as_ref().and_then(|zone| zone.check(&at.key("zone")));
        [zone, named, edge, unported(&route.target).map(|reason| at.key("target").refuse(reason)), query].into_iter().flatten()
    });
    let addressed = rows.iter().filter_map(|(at, route, address)| Some(((route.visibility, &address.as_ref().ok()?.as_ref()?.fqdn), route, at)));
    let directories = addressed.clone().filter(|(_, route, _)| matches!(route.target, Target::Identity)).map(|(host, ..)| host).collect::<BTreeSet<_>>();
    let claims = addressed.map(|(host, route, at)| {
        let path = route.path.as_ref().filter(|path| path.as_ref() != "/" && !directories.contains(&host));
        ((host, path), at.clone())
    });
    let claimed = repeated(claims, |((_, host), path)| format!("`{host}{}` is stated more than once", path.map_or("", AsRef::as_ref)));
    refused.chain(claimed).collect()
}

fn contact_address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<EmailAddress, D::Error> {
    let found = String::deserialize(deserializer)?;
    EmailAddress::parse_with_options(&found, Options::default().without_display_text()).map_err(D::Error::custom)
}
