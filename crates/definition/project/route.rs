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
use crate::environment::{Environment, Scope};
use crate::errors::{InvalidValue, Refusal, Site, led, repeated};
use crate::literal;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Addressed {
    pub address: Hostname,
    #[serde(flatten)]
    pub route: Route,
}

impl fmt::Display for Addressed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, route: Route { target, path, timeout, visibility, edge, .. } } = self;
        let (path, edge, timeout) = (led("", path.as_ref()), led(" via ", edge.as_ref()), led(" with a timeout of ", *timeout));
        write!(f, "{visibility} route {}{path} to {target}{edge}{timeout}", address.fqdn)
    }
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
    #[schemars(description = "Time to live for managed DNS records, in seconds. Zones outside Cloudflare need one.")]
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

impl Environment {
    #[must_use]
    pub fn route_zone<'zone>(&'zone self, route: &'zone Route) -> Option<&'zone DnsZone> { route.zone.as_ref().or(self.zone.as_ref()) }

    pub fn route_address(&self, route: &Route) -> Result<Option<Hostname>, InvalidValue> {
        self.route_zone(route)
            .map(|zone| {
                let subdomain = match (&self.label, &route.subdomain, matches!(route.target, Target::Identity)) {
                    (None, Some(subdomain), _) => Some(subdomain.clone()),
                    (None, None, true) => Some(literal!(Domain, "auth")),
                    (None, None, false) => None,
                    (Some(label), Some(subdomain), _) => Some(Domain::try_new(format!("{label}-{subdomain}"))?),
                    (Some(label), None, true) => Some(Domain::try_new(format!("auth-{label}"))?),
                    (Some(label), None, false) => Some(Domain::try_new(label.to_string())?),
                };
                let fqdn = match &subdomain {
                    Some(subdomain) => Domain::try_new(format!("{subdomain}.{}", zone.id().domain))?,
                    None => zone.id().domain.clone(),
                };
                Ok(Hostname { zone: zone.id().clone(), subdomain, fqdn })
            })
            .transpose()
    }

    #[must_use]
    pub fn addressed_routes(&self, apps: &[App]) -> (Vec<(Site, Addressed)>, Vec<Refusal>) {
        let root = Site::from(&self.id);
        let refused = |at: Site, invalid: InvalidValue| at.refuse(invalid.to_string());
        let stated = root.rows("routes", self.routes.iter().cloned()).map(|(at, route)| match self.addressed(route) {
            Ok(found) => Ok(found.map(|addressed| (at, addressed))),
            Err(invalid) => Err(refused(at.key("subdomain"), invalid)),
        });
        let (stated, mut unaddressed): (Vec<_>, Vec<_>) = stated.partition_result();
        let mut routes = stated.into_iter().flatten().collect_vec();
        let serving = apps.iter().filter(|app| self.runs(&app.id)).flat_map(|app| app.processes().filter(|(_, process)| app.serving_port(process).is_some()).map(|(name, _)| Address::from(&app.id).child(Segment::Process(name.clone()))));
        let zone = self.zone.as_ref().map(|_| root.key("zone"));
        match (zone, serving.collect_vec().as_slice()) {
            (Some(at), [only]) if self.routes.iter().all(|route| route.target != Target::Declared(only.clone())) => match self.addressed(Route { target: Target::Declared(only.clone()), .. }) {
                Ok(derived) => routes.extend(derived.filter(|derived| routes.iter().all(|(_, held)| held.address.fqdn != derived.address.fqdn)).map(|derived| (at, derived))),
                Err(invalid) => unaddressed.push(refused(root.key("label"), invalid)),
            },
            (Some(at), several @ [_, _, ..]) if self.routes.is_empty() => {
                unaddressed.push(at.refuse(format!("no route says which of {} answers here", several.iter().format_with(", ", |address, write| write(&format_args!("`{address}`"))))));
            }
            _ => (),
        }
        let unentered = routes.first().filter(|_| self.ingress.is_none()).map(|(at, route)| at.clone().refuse(format!("`{}` answers here, and no `ingress` names the machine it enters at", route.address.fqdn)));
        let is_timed = |route: &Route| route.visibility == Visibility::Private || matches!(self.route_zone(route), None | Some(DnsZone::Cloudflare(_) | DnsZone::External { .. }));
        let untimed = routes.iter().filter(|(_, routed)| !is_timed(&routed.route)).filter(|_| self.ingress.as_ref().is_some_and(|ingress| ingress.ttl.is_none()));
        let untimed = untimed.map(|(_, routed)| root.keys(&["ingress", "ttl"]).refuse(format!("the zone of `{}` needs a TTL for the records of the routes", routed.address.fqdn)));
        unaddressed.extend(unentered.into_iter().chain(untimed.take(1)));
        (routes, unaddressed)
    }

    fn addressed(&self, route: Route) -> Result<Option<Addressed>, InvalidValue> { Ok(self.route_address(&route)?.map(|address| Addressed { address, route })) }

    #[must_use]
    pub fn served_zones(&self, apps: &[App]) -> BTreeSet<&DnsZone> {
        let (routes, _) = self.addressed_routes(apps);
        let is_private = |zone: &DnsZone| {
            let mut uses = routes.iter().filter(|(_, route)| route.address.zone == *zone.id()).map(|(_, route)| route.route.visibility).peekable();
            uses.peek().is_some() && uses.all(|visibility| visibility == Visibility::Private)
        };
        self.zone.iter().chain(self.routes.iter().filter_map(|route| route.zone.as_ref())).filter(|zone| !is_private(zone)).collect()
    }

    pub fn public_ingress<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed>) -> Option<&Ingress> {
        self.ingress.as_ref().filter(|_| routes.into_iter().any(|entry| entry.route.visibility == Visibility::Public && entry.route.edge.is_none()))
    }
}

pub(crate) fn hosts(scopes: &[Scope<'_>]) -> Vec<Refusal> {
    let first = scopes.iter().flat_map(|scope| scope.routes.iter().rev().map(|(at, Addressed { address, route })| ((route.visibility, &address.fqdn), at.clone())).collect::<BTreeMap<_, _>>());
    repeated(first, |(_, host)| format!("`{host}` answers in more than one environment"))
}

pub(crate) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { site: root, environment, .. } = scope;
    let rows = root.rows("routes", &environment.routes).map(|(at, route)| (at, route, environment.route_address(route))).collect_vec();
    let unported = |target: &Target| {
        let Target::Declared(address) = target else { return None };
        match address.segments() {
            [Segment::App(_), Segment::Process(_)] =>
                match ProcessReference::try_from(address).map_err(|invalid| invalid.to_string()).and_then(|reference| scope.process(&reference)) {
                    Ok(Some((app, process))) if app.serving_port(process).is_none() => Some(format!("`{address}` listens on no port")),
                    Ok(_) => None,
                    Err(reason) => Some(reason),
                },
            [Segment::Container(name)] => {
                let mut containers = environment.containers.iter().filter(|container| container.id.name() == name);
                scope.absent(address.clone()).or_else(|| containers.all(|container| container.port.is_none()).then(|| format!("`{address}` states no `port`")))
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
