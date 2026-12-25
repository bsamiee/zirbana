use core::net::IpAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use email_address::{EmailAddress, Options};
use itertools::Itertools;
use serde::Serialize;

use crate::app::App;
use crate::app::process::RoutePath;
use crate::environment::{Environment, Scope, divided};
use crate::errors::{InvalidValue, Refusal, Site, led, repeated};
use crate::machine::{Capacity, Ssh};
use crate::names::{Domain, HttpsEndpoint, text};
use crate::provider::{DnsZone, cloudflare};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, Origin, ProcessReference, ResourceOptions, Segment};
use crate::schema::{Annotation, builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[record]
#[schemars(description = "Map a hostname and path to an app process, container, or identity endpoint.", transform = builder(&["target"]))]
pub struct Route {
    #[schemars(description = "Process, container, or identity endpoint that receives matching requests.")]
    pub target: Target,
    #[schemars(description = "Subdomain within the DNS zone. Defaults to the zone apex for workloads and `auth` for identity.")]
    pub subdomain: Option<Domain> = None,
    #[schemars(description = "URL path prefix that matches the path and its descendants. Defaults to `/`.")]
    pub path: Option<RoutePath> = None,
    #[schemars(description = "Time the reverse proxy waits for an upstream response. Omit for no limit.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "DNS zone override for this route. Defaults to the environment's zone.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers only at the ingress machine's addresses in the environment's networks.")]
    pub visibility: Visibility = Visibility::Public,
    #[schemars(description = "Edge network that publishes the route without opening a port of the ingress machine. Every public route of one hostname states the same edge.")]
    pub edge: Option<Edge> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Route {
    const fn is_direct(&self) -> bool { matches!(self, Self { target: Target::Declared(_), visibility: Visibility::Public, edge: None, .. }) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hostname {
    pub zone: DnsZone,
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

#[words(Default)]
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

impl Target {
    #[must_use]
    pub const fn declared(&self) -> Option<&Address> {
        match self {
            Self::Declared(address) => Some(address),
            Self::Identity => None,
        }
    }
}

impl<T> From<T> for Target
where Address: From<T>
{
    fn from(value: T) -> Self { Self::Declared(value.into()) }
}

// --- [EDGE]

#[record(derive_more::Display, derive_more::From)]
pub enum Edge {
    #[serde(rename = "cloudflare.tunnel")]
    #[schemars(transform = builder(&[]))]
    #[display("Cloudflare Tunnel{}", if _0.cache { " with caching" } else { "" })]
    Tunnel(cloudflare::Tunnel),
}

// --- [INGRESS]

#[record]
#[schemars(description = "Machine that receives the requests for every route, and the addresses that DNS records lead to.", transform = builder(&["machine"]))]
pub struct Ingress {
    #[schemars(description = "The machine holding the stable route endpoint.")]
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Stable IPv4 and IPv6 addresses that DNS records lead to. Omit to use the IP address the engine reaches the machine at.")]
    pub addresses: Vec<IpAddr> = Vec::new(),
    #[schemars(description = "Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one.")]
    pub ttl: Option<NonZero<u32>> = None,
    #[schemars(description = "Account that orders TLS certificates for public routes. Omit to answer them over HTTP.")]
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
#[schemars(description = "ACME account that orders the TLS certificates of public routes.", transform = builder(&["email"]))]
pub struct Acme {
    #[schemars(description = "Contact address for the ACME account.")]
    pub email: Email,
    #[schemars(description = "The ACME directory URL over HTTPS. Omit it to use the ingress provider's default.")]
    pub directory: Option<HttpsEndpoint> = None,
}

text! {
    Email(named "an email address such as `ops@example.com`, with no name before it")
        where |address: &str| EmailAddress::parse_with_options(address, Options::default().without_display_text()).is_ok();
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADDRESSES]

impl Environment {
    #[must_use]
    pub fn route_zone<'zone>(&'zone self, route: &'zone Route) -> Option<&'zone DnsZone> { route.zone.as_ref().or(self.zone.as_ref()) }

    pub fn route_address(&self, route: &Route) -> Result<Option<Hostname>, InvalidValue> {
        let addressed = self.route_zone(route).map(|zone| {
            let domain = zone.id().domain();
            let subdomain = route.subdomain.as_ref().map(AsRef::<str>::as_ref).or_else(|| (route.target == Target::Identity).then_some("auth"));
            let fqdn = match (&self.label, subdomain) {
                (None, None) => Ok(domain.clone()),
                (None, Some(subdomain)) => format!("{subdomain}.{domain}").parse(),
                (Some(label), None) => format!("{label}.{domain}").parse(),
                (Some(label), Some(subdomain)) => format!("{label}-{subdomain}.{domain}").parse(),
            };
            fqdn.map(|fqdn| Hostname { zone: zone.clone(), fqdn })
        });
        addressed.transpose()
    }

    #[must_use]
    pub fn addressed_routes(&self, apps: &[App]) -> (Vec<(Site, Addressed)>, Vec<Refusal>) {
        let root = Site::from(&self.id);
        let addressed = |at: Site, field: Site, route: Route| match self.route_address(&route) {
            Ok(address) => address.map(|address| Ok((at, Addressed { address, route }))),
            Err(invalid) => Some(Err(field.refuse(invalid.to_string()))),
        };
        let stated = root.rows("routes", &self.routes).filter_map(|(at, route)| addressed(at.clone(), at.key("subdomain"), route.clone())).collect_vec();
        let is_free = |host: &Domain| stated.iter().flatten().all(|(_, held)| held.address.fqdn != *host);
        let implied = self.implied_route(apps).and_then(|route| addressed(root.key("zone"), root.key("label"), route));
        let implied = implied.filter(|implied| implied.as_ref().map_or(true, |(_, held)| is_free(&held.address.fqdn)));
        iter::chain(stated, implied).partition_result()
    }

    fn implied_route(&self, apps: &[App]) -> Option<Route> {
        self.zone.as_ref()?;
        let only = listening(apps.iter().filter(|app| self.runs(&app.id))).into_iter().exactly_one().ok()?;
        let target = Target::Declared(only);
        self.routes.iter().all(|route| route.target != target).then_some(Route { target, .. })
    }

    #[must_use]
    pub fn served_zones<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed, IntoIter: Clone>) -> BTreeSet<&DnsZone> {
        let routes = routes.into_iter();
        let answering = |visibility: Visibility| routes.clone().filter(move |held| held.route.visibility == visibility).map(|held| held.address.zone.id()).collect::<BTreeSet<_>>();
        let private = &answering(Visibility::Private) - &answering(Visibility::Public);
        let is_adopted = |zone: &DnsZone| matches!(zone.managed(), Some((Origin::Adopt(_), _)));
        self.zones().map(|(_, zone)| zone).filter(|&zone| is_adopted(zone) || !private.contains(zone.id())).collect()
    }

    pub fn public_ingress<'route>(&self, routes: impl IntoIterator<Item = &'route Addressed>) -> Option<&Ingress> {
        self.ingress.as_ref().filter(|_| routes.into_iter().any(|held| held.route.is_direct()))
    }
}

fn listening<'app>(apps: impl IntoIterator<Item = &'app App>) -> BTreeSet<Address> {
    let processes = apps.into_iter().flat_map(|app| {
        let served = app.processes().filter(move |(_, process)| app.serving_port(process).is_some());
        served.map(move |(name, _)| Address::from(&app.id).child(Segment::Process(name.clone())))
    });
    processes.collect()
}

// --- [RULES]

const fn claim(held: &Addressed) -> (Visibility, &Domain) { (held.route.visibility, &held.address.fqdn) }

pub(crate) fn hosts(scopes: &[Scope<'_>]) -> Vec<Refusal> {
    let first = scopes.iter().flat_map(|scope| scope.routes.iter().rev().map(|(at, held)| (claim(held), at.clone())).collect::<BTreeMap<_, _>>());
    repeated(first, |(_, host)| format!("another environment already answers at `{host}`. Give one of them a `label`"))
}

pub(crate) fn check(scope: &Scope<'_>) -> Vec<Refusal> { iter::chain(check_routes(scope), check_hosts(scope)).chain(check_ingress(scope)).collect() }

fn check_routes(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, running, .. } = scope;
    let ported = environment.containers.iter().filter(|container| container.port.is_some()).map(|container| container.id.name()).collect::<BTreeSet<_>>();
    let unanswered = |target: &Target| {
        let address = target.declared()?;
        match (ProcessReference::try_from(address), address.segments()) {
            (Ok(ProcessReference { app, process }), _) => scope.app(&app).map_or_else(Some, |app| app?.unserved(&process)),
            (Err(_), [Segment::Container(name)]) => scope.absent(address.clone()).or_else(|| (!ported.contains(name)).then(|| format!("`{address}` states no `port`"))),
            (Err(_), _) => Some(format!("a route reaches a process, a container or `identity`, and `{address}` is none of them")),
        }
    };
    let stated = site.rows("routes", &environment.routes).flat_map(|(at, route)| {
        let (target, zone) = (&route.target, environment.route_zone(route));
        let unzoned = zone.is_none().then(|| format!("{target} has no DNS zone to answer under. State `zone` here or in `{}`", environment.id));
        let untunnelled = route.edge.as_ref().and(zone).and_then(|zone| match (route.visibility, zone) {
            (Visibility::Public, DnsZone::Cloudflare(_)) => None,
            (Visibility::Public, _) => Some(format!("a tunnel publishes in a Cloudflare zone, and `{}` is at another provider", zone.id())),
            (Visibility::Private, _) => Some(format!("a tunnel publishes {target}, and its route is private. Leave out one of the two")),
        });
        let faults = [("target", unanswered(target)), ("zone", unzoned), ("edge", untunnelled)];
        faults.into_iter().filter_map(move |(field, reason)| Some(at.key(field).refuse(reason?)))
    });
    let unrouted = if environment.zone.is_some() && environment.routes.is_empty() { listening(running.iter().copied()) } else { BTreeSet::new() };
    let unchosen = (unrouted.len() > 1).then(|| {
        let several = unrouted.iter().format_with(", ", |address, write| write(&format_args!("`{address}`")));
        site.key("zone").refuse(format!("no route says which of {several} answers here"))
    });
    stated.chain(unchosen).collect()
}

fn check_hosts(Scope { routes, .. }: &Scope<'_>) -> Vec<Refusal> {
    let directories = routes.iter().filter(|(_, held)| held.route.target == Target::Identity).map(|(_, held)| claim(held)).collect::<BTreeSet<_>>();
    let claims = routes.iter().map(|(at, held)| {
        let path = held.route.path.as_ref().map(AsRef::<str>::as_ref).filter(|path| *path != "/" && !directories.contains(&claim(held)));
        ((claim(held), path), at.clone())
    });
    let claimed = repeated(claims, |(host @ (_, name), path)| match path {
        None if directories.contains(host) => format!("`identity` takes all of `{name}`. Give the other route a subdomain of its own"),
        path => format!("another route already answers at `{name}{}`", path.unwrap_or_default()),
    });
    let public = routes.iter().filter(|(_, held)| held.route.visibility == Visibility::Public);
    let entrances = public.clone().map(|(at, held)| (&held.address.fqdn, (held.address.zone.id(), &held.route.edge), at.clone()));
    let entrances = divided(entrances, |host| format!("one DNS record leads to `{host}`, and its public routes state different zones or edges"));
    let tunnels = public.filter_map(|(at, held)| {
        let Edge::Tunnel(cloudflare::Tunnel { credential, origin, options, .. }) = held.route.edge.as_ref()?;
        Some((held.address.zone.id(), (credential, origin, options), at.key("edge")))
    });
    let tunnels = divided(tunnels, |zone| format!("one tunnel publishes the routes of `{zone}`, and they state it differently. Only `cache` can differ"));
    claimed.into_iter().chain(entrances).chain(tunnels).collect()
}

fn check_ingress(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, routes, .. } = scope;
    let at = site.key("ingress");
    let Some(Ingress { machine, addresses, ttl, .. }) = &environment.ingress else {
        let unreached = routes.first().map(|(_, held)| format!("no machine receives the requests for `{}`. State an `ingress` on one of the environment's machines", held.address.fqdn));
        return unreached.map(|reason| at.refuse(reason)).into_iter().collect();
    };
    let direct = || routes.iter().map(|(_, held)| held).filter(|held| held.route.is_direct());
    let named = match scope.machine(machine).map(|machine| &machine.capacity) {
        Some(Capacity::Ssh(Ssh { host, .. })) if addresses.is_empty() && host.as_ref().parse::<IpAddr>().is_err() => Some(host),
        _ => None,
    };
    let unlocated = named.zip(direct().next()).map(|(name, held)| {
        let reason = format!("a DNS record of `{}` needs an IP address, and `{machine}` is reached by the name `{name}`", held.address.fqdn);
        at.key("addresses").refuse(reason)
    });
    let untimed = direct().find(|held| ttl.is_none() && !matches!(held.address.zone, DnsZone::Cloudflare(_) | DnsZone::External { .. }));
    let untimed = untimed.map(|held| at.key("ttl").refuse(format!("the provider of `{}` needs a time to live for each DNS record, such as 300", held.address.zone.id())));
    iter::chain(unlocated, untimed).collect()
}
