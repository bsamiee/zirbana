use core::net::IpAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use email_address::{EmailAddress, Options};
use itertools::Itertools;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use strum::VariantArray;

use crate::app::App;
use crate::app::process::{HttpPath, optional_route_path};
use crate::environment::{AddressedRoute, Environment};
use crate::errors::{Refusal, Site, led, repeated};
use crate::names::Domain;
use crate::network::HttpsEndpoint;
use crate::provider::{DnsZone, cloudflare};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ProcessReference, ResourceOptions, Segment, ZoneId};
use crate::schema::{Annotation, builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Map a hostname and path to an app process, container, or identity endpoint.", transform = builder(&["target"]))]
pub struct Route {
    #[schemars(description = "Process, container, or identity endpoint that receives matching requests.")]
    pub target: Target,
    #[schemars(description = "Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity.")]
    pub subdomain: Option<Domain> = None,
    #[schemars(description = "URL path prefix that matches the path and its descendants. Defaults to `/`.", with = "Option<String>")]
    #[serde(deserialize_with = "optional_route_path")]
    pub path: Option<HttpPath> = None,
    #[schemars(description = "Time the reverse proxy waits for an upstream response. Omit to use the proxy's default.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "DNS zone override for this route. Defaults to the environment's zone.")]
    pub zone: Option<DnsZone> = None,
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

#[words(Default, VariantArray)]
pub enum Visibility {
    #[default]
    Public,
    Private,
}

#[record(derive_more::Display)]
#[serde(expecting = "expected a declared process or container, or `identity`")]
#[schemars(inline)]
pub enum Target {
    #[display("`identity`")]
    Identity,
    #[serde(untagged)]
    #[display("`{_0}`")]
    Declared(#[schemars(transform = Annotation::Reference(vec!["process", "container"]))] Address),
}

// --- [EDGE]

#[record(derive_more::Display)]
pub enum Edge {
    #[serde(rename = "cloudflare.tunnel")]
    #[schemars(transform = builder(&[]))]
    #[display("Cloudflare Tunnel{}", if _0.cache { " with caching" } else { "" })]
    Tunnel(cloudflare::Tunnel),
}

// --- [INGRESS]

#[record]
#[schemars(transform = builder(&["machine"]))]
pub struct Ingress {
    #[schemars(description = "The machine holding the stable route endpoint.")]
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses.")]
    pub addresses: Vec<IpAddr> = Vec::new(),
    #[schemars(description = "Time to live for managed DNS records, in seconds.")]
    pub ttl: Option<NonZero<u32>> = None,
    pub certificates: Option<Acme> = None,
}

impl Ingress {
    pub const HTTP_PORT: u16 = 80;
    pub const HTTPS_PORT: u16 = 443;

    pub fn ports(&self) -> impl Iterator<Item = u16> + Clone + use<> { iter::chain([Self::HTTP_PORT], self.certificates.as_ref().map(|_| Self::HTTPS_PORT)) }
}

impl fmt::Display for Ingress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, addresses, ttl, certificates } = self;
        write!(f, "{machine}{}{}", led(" at ", (!addresses.is_empty()).then(|| addresses.iter().format(", "))), led(" with DNS TTL ", ttl.map(|ttl| format!("{ttl}s"))))?;
        certificates.iter().try_for_each(|Acme { email, directory }| write!(f, " with ACME for {email}{}", led(" via ", directory.as_ref())))
    }
}

#[record]
#[schemars(transform = builder(&["email"]))]
pub struct Acme {
    #[schemars(description = "Contact address for the ACME account.")]
    #[serde(deserialize_with = "contact_address", serialize_with = "serde_with::As::<serde_with::DisplayFromStr>::serialize")]
    #[schemars(with = "String")]
    pub email: EmailAddress,
    #[schemars(description = "The ACME directory URL over HTTPS. Omit it to use the ingress provider's default.")]
    pub directory: Option<HttpsEndpoint> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn hosts(environments: &[Environment], apps: &[App]) -> Vec<Refusal> {
    let (answered, refused): (Vec<_>, Vec<_>) = environments.iter().map(|environment| environment.addressed_routes(apps)).unzip();
    let first = answered.into_iter().flat_map(|routes| routes.into_iter().rev().map(|(at, AddressedRoute { address, route })| ((route.visibility, address.fqdn), at)).collect::<BTreeMap<_, _>>());
    repeated(first, |(_, host)| format!("`{host}` answers in more than one environment")).into_iter().chain(refused.into_iter().flatten()).collect()
}

pub(crate) fn check(root: &Site, environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let rows = root.rows("routes", &environment.routes).map(|(at, route)| (at, route, environment.route_address(route))).collect_vec();
    let unported = |target: &Target| {
        let Target::Declared(address) = target else { return None };
        match address.segments() {
            [Segment::App(_), Segment::Process(_)] =>
                match ProcessReference::try_from(address).map_err(|invalid| invalid.to_string()).and_then(|reference| environment.process(declared, &reference)) {
                    Ok(Some((app, process))) if app.serving_port(process).is_none() => Some(format!("`{address}` listens on no port")),
                    Ok(_) => None,
                    Err(reason) => Some(reason),
                },
            [Segment::Container(name)] => {
                let mut containers = environment.containers.iter().filter(|container| container.id.name() == name);
                environment.absent(address.clone()).or_else(|| containers.all(|container| container.port.is_none()).then(|| format!("`{address}` states no `port`")))
            }
            _ => Some(format!("a route reaches a process, a container or `identity`, and `{address}` is none of them")),
        }
    };
    let refused = rows.iter().flat_map(|(at, route, address)| {
        let public = route.visibility == Visibility::Public && matches!(environment.route_zone(route), Some(DnsZone::Cloudflare(_)));
        let named = match address {
            Ok(Some(_)) | Err(_) => None,
            Ok(None) => Some(at.key("zone").refuse(format!("`{}` states no `zone` to answer under", environment.id))),
        };
        let edge = (route.edge.is_some() && !public).then(|| at.key("edge").refuse("a tunnel needs a public route in a Cloudflare zone"));
        let zone = route.zone.as_ref().and_then(|zone| zone.check(&at.key("zone")));
        [zone, named, edge, unported(&route.target).map(|reason| at.key("target").refuse(reason))].into_iter().flatten()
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
