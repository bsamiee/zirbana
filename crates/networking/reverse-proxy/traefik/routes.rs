use core::net::SocketAddr;
use core::{borrow::Borrow, fmt, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use itertools::{Itertools, chain};
use sha2::{Digest, Sha256};

use super::RouteError;
use super::configuration::{
    ForwardingTimeouts, Health, Middleware, RespondingTimeouts, Router, Routes, Section, Server, Service, Tls, Transport, WeightedHealth, WeightedService, host_rule, method_rule, normalize_hostname,
    normalize_path, path_rule,
};
use super::health::{Answers, Check, Connection, Expected, HealthRequest, Inquiry, Probe, UnreadyBackend};
use super::startup::{self, EntryPoint};

// --- [VALUES] --------------------------------------------------------------------------

const SECURED: &str = "/tls";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [BACKENDS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Endpoint {
    Socket(SocketAddr),
    Name { host: String, port: NonZero<u16> },
}

impl Endpoint {
    pub(super) fn parse(authority: &str) -> Option<Self> {
        let named = || authority.rsplit_once(':').and_then(|(host, port)| Some(Self::Name { host: host.to_owned(), port: port.parse().ok()? }));
        authority.parse().map(Self::Socket).ok().or_else(named)
    }

    #[cfg(feature = "docker")]
    pub(super) fn parts(&self) -> (String, String) {
        match self {
            Self::Socket(socket) => (socket.ip().to_string(), socket.port().to_string()),
            Self::Name { host, port } => (host.clone(), port.to_string()),
        }
    }
}

impl From<SocketAddr> for Endpoint {
    fn from(socket: SocketAddr) -> Self { Self::Socket(socket) }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Socket(socket) => fmt::Display::fmt(socket, out),
            Self::Name { host, port } => write!(out, "{host}:{port}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Protocol {
    #[display("http")]
    Http1,
    #[display("h2c")]
    Http2,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpBackend {
    pub endpoint: Endpoint,
    pub protocol: Protocol = Protocol::Http1,
    pub probe: Option<Probe<Check>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpBackend {
    pub endpoint: Endpoint,
    pub probe: Option<Probe<Connection>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(unevaluated_default_field_value, reason = "The default names no type parameter, so every instance evaluates it alike")]
pub struct Revision<Backend> {
    pub weight: NonZero<u32> = NonZero::<u32>::MIN,
    pub backends: Vec<Backend>,
}

// --- [ROUTES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRoute<'route> {
    pub entry_point: EntryPoint<'route>,
    pub host: Option<&'route str> = None,
    pub path: Option<&'route str> = None,
    pub methods: Vec<Method> = Vec::new(),
    pub request_headers: BTreeMap<String, Option<String>> = BTreeMap::new(),
    pub response_timeout: Option<Duration> = None,
    pub revisions: BTreeMap<&'route str, Revision<HttpBackend>>,
}

impl HttpRoute<'_> {
    #[must_use]
    pub fn name(&self) -> String {
        let methods = self.methods.iter().flat_map(|method| [" ", method.as_str()]).collect::<String>();
        let requests = Sha256::digest([normalize_path(self.prefix()), methods.into_bytes()].concat());
        format!("{}_{}_{}", self.entry_point.name, self.host.map_or_default(normalize_hostname), hex::encode(requests))
    }

    fn prefix(&self) -> &str { self.path.unwrap_or("/") }

    fn backends(&self) -> impl Iterator<Item = &HttpBackend> { self.revisions.values().flat_map(|revision| &revision.backends) }

    fn router(&self, middlewares: Vec<String>) -> Result<Router, RouteError> {
        let (path, host) = (self.prefix(), self.host.map(normalize_hostname));
        (path.starts_with('/') && !path.contains(['?', '#'])).ok_or_else(|| RouteError::Path { host: self.host.unwrap_or("any host").to_owned(), path: path.to_owned() })?;
        let prefix = normalize_path(path);
        let specificity = host.as_deref().map_or(0, |name| 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*.")));
        let matchers = [host.as_deref().map(host_rule), (path != "/").then(|| path_rule(&prefix)), (!self.methods.is_empty()).then(|| method_rule(&self.methods))];
        let matched = matchers.into_iter().flatten().reduce(|rule, matcher| format!("{rule} && {matcher}")).unwrap_or_else(|| path_rule(&prefix));
        Ok(Router {
            entry_points: BTreeSet::from([self.entry_point.name.to_owned()]),
            rule: [matched.as_str(), self.entry_point.condition()].concat(),
            priority: 2 * ((specificity << 20) + prefix.len()) + usize::from(!self.methods.is_empty()),
            service: self.name(),
            middlewares,
            tls: None,
            responding_timeouts: Some(RespondingTimeouts { read_timeout: Some("0ns".to_owned()) }),
        })
    }

    fn transport(&self) -> Transport {
        let limit = self.response_timeout.filter(|limit| !limit.is_zero()).and_then(|limit| i64::try_from(limit.as_nanos()).ok());
        let answered = self.backends().filter_map(|backend| backend.probe.as_ref()).map(|probe| probe.timeout).max().filter(|_| self.backends().count() > 1);
        let forwarding_timeouts = ForwardingTimeouts {
            dial: answered.map(|timeout| format!("{}ns", timeout.as_nanos())),
            response_header: limit.map(|nanos| format!("{nanos}ns")),
            idle_connection: "1000000000ns".to_owned(),
        };
        Transport::Http { max_idle_conns_per_host: u16::MAX.into(), forwarding_timeouts }
    }

    fn draft(&self) -> Result<Draft, RouteError> {
        let route = self.name();
        let custom_request_headers = self.request_headers.iter().map(|(header, value)| (header.clone(), value.clone().unwrap_or_default())).collect::<BTreeMap<_, _>>();
        let headers = (!custom_request_headers.is_empty()).then(|| (format!("{route}_headers"), Middleware::Headers { custom_request_headers }));
        let retry = Some(self.backends().count()).filter(|attempts| *attempts > 1).map(|attempts| (Middleware::retry_name(&route), Middleware::Retry { attempts }));
        let middlewares = chain!(removal(&route, &self.entry_point), headers, retry).collect::<Vec<_>>();
        let router = self.router(middlewares.iter().map(|(name, _)| name.clone()).collect())?;
        let hostname = self.host.filter(|host| !host.starts_with('*'));
        let upstreams = upstreams(&self.revisions, |HttpBackend { endpoint, protocol, probe }| {
            (endpoint.clone(), Server::Http { url: format!("{protocol}://{endpoint}") }, probe.as_ref().map(|probe| probe.inquiry(hostname)))
        })?;
        let section = Section {
            routers: routers(&route, &self.entry_point, &router),
            middlewares: middlewares.into_iter().collect(),
            transports: BTreeMap::from([(route.clone(), self.transport())]),
            ..Section::default()
        };
        Ok(Draft { layer: Layer::Http, route, section, upstreams })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TcpRoute<'route> {
    pub entry_point: EntryPoint<'route>,
    pub revisions: BTreeMap<&'route str, Revision<TcpBackend>>,
}

impl TcpRoute<'_> {
    #[must_use]
    pub fn name(&self) -> String { self.entry_point.name.to_owned() }

    fn draft(&self) -> Result<Draft, RouteError> {
        let route = self.name();
        let router = Router { entry_points: BTreeSet::from([route.clone()]), rule: r#"HostSNI("*")"#.to_owned(), priority: 1, service: route.clone(), ..Router::default() };
        let upstreams =
            upstreams(&self.revisions, |TcpBackend { endpoint, probe }| (endpoint.clone(), Server::Tcp { address: endpoint.to_string() }, probe.as_ref().map(Probe::<Connection>::inquiry)))?;
        let transport = Transport::Tcp { termination_delay: "-1ns".to_owned() };
        let section = Section { routers: routers(&route, &self.entry_point, &router), transports: BTreeMap::from([(route.clone(), transport)]), ..Section::default() };
        Ok(Draft { layer: Layer::Tcp, route, section, upstreams })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::From)]
pub enum Route<'route> {
    Http(HttpRoute<'route>),
    Tcp(TcpRoute<'route>),
}

impl Route<'_> {
    fn draft(&self) -> Result<Draft, RouteError> {
        match self {
            Self::Http(route) => route.draft(),
            Self::Tcp(route) => route.draft(),
        }
    }
}

impl fmt::Display for Route<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(route) => write!(out, "{}{} on {}", route.host.unwrap_or("any host "), route.prefix(), route.entry_point.name),
            Self::Tcp(route) => write!(out, "every connection on {}", route.entry_point.name),
        }
    }
}

// --- [DRAFTS]

#[derive(Debug, Clone, Copy)]
enum Layer {
    Http,
    Tcp,
}

#[derive(Debug)]
struct Upstream {
    revision: String,
    weight: usize,
    endpoint: Endpoint,
    server: Server,
    inquiry: Option<Inquiry>,
}

impl Upstream {
    fn requests(&self) -> impl Iterator<Item = HealthRequest> { self.inquiry.iter().flat_map(|inquiry| inquiry.requests(&self.server, &self.endpoint)) }

    fn judged(&self, answers: &Answers, former: Option<&Health>) -> Result<Member<'_>, Box<UnreadyBackend>> {
        let Some(inquiry) = &self.inquiry else { return Ok(Member { upstream: self, .. }) };
        match (inquiry.outcome(self.requests(), answers), inquiry.known(former)) {
            (Ok(expected), _) => Ok(Member { upstream: self, health: Some(inquiry.health(expected)), .. }),
            (Err(failure), Some(known)) => Ok(Member { upstream: self, health: Some(known.regular().hastened()), failure: Some(failure) }),
            (Err(failure), None) => Err(failure),
        }
    }
}

struct Member<'draft> {
    upstream: &'draft Upstream,
    health: Option<Health> = None,
    failure: Option<Box<UnreadyBackend>> = None,
}

impl Member<'_> {
    fn slot(&self) -> (&str, Option<&Health>, &Server) { (&self.upstream.revision, self.health.as_ref(), &self.upstream.server) }
}

struct Balancer<'member> {
    name: String,
    revision: &'member str,
    weight: usize,
    service: Service,
}

#[derive(Debug)]
struct Draft {
    layer: Layer,
    route: String,
    section: Section,
    upstreams: Vec<Upstream>,
}

impl Draft {
    fn assumed(&self) -> Routes { self.routes(&self.upstreams.iter().map(|upstream| Member { upstream, health: upstream.inquiry.as_ref().map(Inquiry::assumed), .. }).collect::<Vec<_>>()) }

    fn kept(&self, former: &Routes) -> Option<Routes> {
        let members = self.upstreams.iter().map(|upstream| match &upstream.inquiry {
            None => Some(Member { upstream, .. }),
            Some(inquiry) => Some(Member { upstream, health: Some(inquiry.known(self.former_health(former, upstream))?.clone()), .. }),
        });
        Some(self.routes(&members.collect::<Option<Vec<_>>>()?))
    }

    fn settle(&self, answers: &Answers, former: &Routes) -> Settled {
        let (members, unready): (Vec<_>, Vec<_>) = self.upstreams.iter().map(|upstream| upstream.judged(answers, self.former_health(former, upstream))).partition_result();
        let silent = members.iter().filter_map(|member| member.failure.as_deref().cloned()).collect::<Vec<_>>();
        let is_deserted = unready.is_empty() && !members.is_empty() && silent.len() == members.len();
        let leaving = former.section(self.layer).backends(&self.route).filter(|(_, server, _)| self.upstreams.iter().all(|upstream| upstream.server != **server));
        let leaving = leaving.map(|(_, server, health)| Some((health?.request(server, server.endpoint()?), health?.expected())));
        let desertions = is_deserted.then(|| Desertion { silent, leaving: leaving.collect() }).into_iter().collect();
        Settled { routes: self.routes(&members), unready: unready.into_iter().map(|failure| *failure).collect(), desertions }
    }

    fn former_health<'former>(&self, former: &'former Routes, upstream: &Upstream) -> Option<&'former Health> {
        let mut backends = former.section(self.layer).backends(&self.route);
        backends.find(|(revision, server, _)| *revision == upstream.revision && **server == upstream.server).and_then(|(.., health)| health)
    }

    fn routes(&self, members: &[Member<'_>]) -> Routes { Routes::of(self.layer, Section { services: self.services(members), ..self.section.clone() }) }

    fn services(&self, members: &[Member<'_>]) -> BTreeMap<String, Service> {
        let route = &self.route;
        let slots = members.iter().sorted_by_key(|member| member.slot()).dedup_by(|member, next| member.slot() == next.slot()).collect::<Vec<_>>();
        let balancers = slots.chunk_by(|member, next| member.upstream.revision == next.upstream.revision).flat_map(|revision| {
            let alike = revision.chunk_by(|member, next| member.health == next.health);
            alike.enumerate().filter_map(move |(index, group)| {
                let Member { upstream: Upstream { revision, weight, .. }, health, .. } = group.first()?;
                let servers = group.iter().map(|member| member.upstream.server.clone()).collect();
                let service = Service::LoadBalancer { servers, servers_transport: Some(route.clone()), health_check: health.clone() };
                Some(Balancer { name: format!("{route}/{index}/{revision}"), revision, weight: *weight, service })
            })
        });
        let balancers = balancers.collect::<Vec<_>>();
        let weighted = weighted(&balancers);
        balancers.into_iter().map(|balancer| (balancer.name, balancer.service)).chain([(route.clone(), weighted)]).collect()
    }
}

#[derive(Debug)]
pub(super) struct Desertion {
    pub(super) silent: Vec<UnreadyBackend>,
    leaving: Vec<Option<(HealthRequest, Expected)>>,
}

impl Desertion {
    pub(super) fn requests(&self) -> impl Iterator<Item = HealthRequest> { self.leaving.iter().flatten().map(|(request, _)| request.clone()) }

    pub(super) fn is_answered(&self, answers: &Answers) -> bool { self.leaving.iter().any(|check| check.as_ref().is_none_or(|(request, expected)| answers.judged(request.clone(), *expected).is_ok())) }
}

#[derive(Debug, Default)]
pub(super) struct Settled {
    pub(super) routes: Routes,
    pub(super) unready: Vec<UnreadyBackend>,
    pub(super) desertions: Vec<Desertion>,
}

impl Settled {
    fn joined(self, other: Self) -> Self {
        Self { routes: self.routes.joined(other.routes), unready: [self.unready, other.unready].concat(), desertions: chain!(self.desertions, other.desertions).collect() }
    }
}

#[derive(Debug)]
pub(super) struct Drafts(BTreeMap<String, Draft>);

impl Drafts {
    pub(super) fn new<'route>(routes: impl IntoIterator<Item: Borrow<Route<'route>>>) -> Result<Self, RouteError> {
        let drafts = routes.into_iter().try_fold(BTreeMap::new(), |mut drafts, route| {
            let route: &Route<'_> = route.borrow();
            let draft = route.draft()?;
            drafts.try_insert(draft.route.clone(), draft).map_err(|_| RouteError::Duplicate { route: route.to_string() })?;
            Ok::<_, RouteError>(drafts)
        });
        drafts.map(Self)
    }

    pub(super) fn requests(&self) -> impl Iterator<Item = HealthRequest> { self.0.values().flat_map(|draft| &draft.upstreams).flat_map(Upstream::requests) }

    pub(super) fn kept(&self, former: &Routes) -> Option<Routes> { self.0.values().try_fold(Routes::default(), |routes, draft| Some(routes.joined(draft.kept(former)?))) }

    pub(super) fn settle(&self, answers: &Answers, former: &Routes) -> Settled { self.0.values().map(|draft| draft.settle(answers, former)).fold(Settled::default(), Settled::joined) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Routes {
    pub fn new<'route>(routes: impl IntoIterator<Item = Route<'route>>) -> Result<Self, RouteError> { Ok(Drafts::new(routes)?.0.values().map(Draft::assumed).fold(Self::default(), Self::joined)) }

    fn of(layer: Layer, section: Section) -> Self {
        match layer {
            Layer::Http => Self { http: section, ..Self::default() },
            Layer::Tcp => Self { tcp: section, ..Self::default() },
        }
    }

    const fn section(&self, layer: Layer) -> &Section {
        match layer {
            Layer::Http => &self.http,
            Layer::Tcp => &self.tcp,
        }
    }

    fn joined(self, other: Self) -> Self { Self { http: self.http.joined(other.http), tcp: self.tcp.joined(other.tcp) } }

    // --- [ENTRY_POINTS]

    #[must_use]
    pub fn reachable(&self, next: &Self, open: &BTreeSet<String>, interchangeable: &[EntryPoint<'_>]) -> Self {
        let is_visited = |entry: &&EntryPoint<'_>| open.contains(entry.name) && next.http.routers.values().any(|router| router.entry_points.contains(entry.name));
        let visited = interchangeable.iter().filter(is_visited).collect::<Vec<_>>();
        let moved = self.http.routers.iter().filter(|(name, _)| routed(name) == name.as_str()).flat_map(|(name, router)| {
            let former = interchangeable.iter().find(|entry| router.entry_points.contains(entry.name));
            visited.iter().filter_map(move |entry| moved(name, router, former.filter(|former| former.name != entry.name)?, entry))
        });
        let [http, tcp] = [&self.http, &self.tcp].map(|section| {
            let routers = section.routers.iter().filter(|(_, router)| router.entry_points.is_subset(open)).map(|(name, router)| (name.clone(), router.clone()));
            Section { routers: routers.collect(), ..section.clone() }
        });
        Self { http: moved.fold(Section::default(), Section::joined).joined(http).routed(), tcp: tcp.routed() }
    }
}

fn moved(name: &str, router: &Router, former: &EntryPoint<'_>, entry_point: &EntryPoint<'_>) -> Option<Section> {
    let moved = format!("{}{}", entry_point.name, name.strip_prefix(former.name)?);
    let (former, removal) = (removal(name, former), removal(&moved, entry_point));
    let kept = router.middlewares.iter().filter(|middleware| former.as_ref().is_none_or(|(removal, _)| removal != *middleware));
    let rule = [router.rule.strip_suffix(EntryPoint::PROXIED).unwrap_or(&router.rule), entry_point.condition()].concat();
    let router = Router { entry_points: BTreeSet::from([entry_point.name.to_owned()]), rule, middlewares: removal.iter().map(|(name, _)| name).chain(kept).cloned().collect(), ..router.clone() };
    Some(Section { routers: routers(&moved, entry_point, &router), middlewares: removal.into_iter().collect(), ..Section::default() })
}

fn routers(route: &str, entry_point: &EntryPoint<'_>, router: &Router) -> BTreeMap<String, Router> {
    let [plain, secured] = [None, Some(Tls { cert_resolver: None })].map(|tls| Router { tls, ..router.clone() });
    match entry_point.tls {
        startup::Tls::Disabled | startup::Tls::Redirect { .. } => BTreeMap::from([(route.to_owned(), plain)]),
        startup::Tls::Optional => BTreeMap::from([(route.to_owned(), plain), (format!("{route}{SECURED}"), secured)]),
        startup::Tls::Terminated => BTreeMap::from([(route.to_owned(), secured)]),
    }
}

pub(super) fn routed(router: &str) -> &str { router.strip_suffix(SECURED).unwrap_or(router) }

fn removal(route: &str, entry_point: &EntryPoint<'_>) -> Option<(String, Middleware)> {
    let custom_request_headers = entry_point.dropped_headers().map(|header| (header.to_owned(), String::new())).collect::<BTreeMap<_, _>>();
    (!custom_request_headers.is_empty()).then(|| (format!("{route}_removed"), Middleware::Headers { custom_request_headers }))
}

// --- [REVISIONS]

fn upstreams<Backend>(revisions: &BTreeMap<&str, Revision<Backend>>, dialed: impl Fn(&Backend) -> (Endpoint, Server, Option<Inquiry>)) -> Result<Vec<Upstream>, RouteError> {
    let qualified = revisions.keys().find(|revision| revision.contains('@'));
    qualified.map_or(Ok(()), |revision| Err(RouteError::Revision { revision: (*revision).to_owned() }))?;
    let weighed = revisions.iter().flat_map(|(revision, Revision { weight, backends })| iter::repeat((*revision, weight.get() as usize)).zip(backends));
    let upstreams = weighed.map(|((revision, weight), backend)| {
        let (endpoint, server, inquiry) = dialed(backend);
        Upstream { revision: revision.to_owned(), weight, endpoint, server, inquiry }
    });
    Ok(upstreams.collect())
}

fn weighted(balancers: &[Balancer<'_>]) -> Service {
    let servers = |revision| balancers.iter().filter(|balancer| balancer.revision == revision).map(|balancer| balancer.service.servers().len()).sum::<usize>();
    let common = balancers.iter().map(|balancer| balancer.revision).dedup().map(servers).product::<usize>();
    let services = balancers.iter().map(|balancer| {
        let weight = balancer.weight * balancer.service.servers().len() * (common / servers(balancer.revision));
        WeightedService { name: balancer.name.clone(), weight }
    });
    Service::Weighted { services: services.collect(), health_check: balancers.iter().all(|balancer| balancer.service.health().is_some()).then_some(WeightedHealth {}) }
}

pub(super) fn attribution(service: &str) -> Option<(&str, &str)> {
    let (route, balancer) = service.split_once('/')?;
    let (_, revision) = balancer.split_once('/')?;
    Some((route, revision))
}
