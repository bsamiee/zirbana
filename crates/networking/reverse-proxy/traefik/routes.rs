use core::net::SocketAddr;
use core::{fmt, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use itertools::Itertools;
use sha2::{Digest, Sha256};

use super::RouteError;
use super::configuration::{
    ForwardingTimeouts, Health, Middleware, RespondingTimeouts, Router, Routes, Server, Service, Tls, Transport, WeightedHealth, WeightedServer, host_rule, method_rule, normalize_hostname,
    normalize_path, path_rule,
};
use super::health::Probe;
use super::startup::EntryPoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Endpoint {
    Socket(SocketAddr),
    Name { host: String, port: NonZero<u16> },
}

impl Endpoint {
    pub(super) const fn port(&self) -> u16 {
        match self {
            Self::Socket(socket) => socket.port(),
            Self::Name { port, .. } => port.get(),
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backend {
    pub endpoint: Endpoint,
    pub probe: Option<Probe> = None,
}

impl From<SocketAddr> for Backend {
    fn from(socket: SocketAddr) -> Self { Self { endpoint: socket.into(), .. } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route<'route> {
    pub entry_point: EntryPoint<'route>,
    pub host: Option<&'route str> = None,
    pub path: Option<&'route str> = None,
    pub methods: Vec<Method> = Vec::new(),
    pub request_headers: BTreeMap<String, String> = BTreeMap::new(),
    pub response_timeout: Option<Duration> = None,
    pub backends: Vec<Backend>,
}

impl Route<'_> {
    #[must_use]
    pub fn name(&self) -> String {
        let methods = self.methods.iter().flat_map(|method| [" ", method.as_str()]).collect::<String>();
        self.identifier(&[normalize_path(self.prefix()), methods.into_bytes()].concat())
    }

    pub(super) fn hostname(&self) -> Option<String> { self.host.filter(|host| !host.starts_with('*')).map(str::to_owned) }

    fn prefix(&self) -> &str { self.path.unwrap_or("/") }

    fn identifier(&self, content: &[u8]) -> String {
        let host = self.host.map_or_default(normalize_hostname);
        format!("{}_{host}_{}", self.entry_point.name, hex::encode(Sha256::digest(content)))
    }

    fn router(&self, service: String, middlewares: Vec<String>) -> Result<Router, RouteError> {
        let (path, host) = (self.prefix(), self.host.map(normalize_hostname));
        (path.starts_with('/') && !path.contains(['?', '#'])).ok_or_else(|| RouteError::Path { host: self.host.unwrap_or("any host").to_owned(), path: path.to_owned() })?;
        let prefix = normalize_path(path);
        let specificity = host.as_deref().map_or(0, |name| 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*.")));
        let matchers = [host.as_deref().map(host_rule), (path != "/").then(|| path_rule(&prefix)), (!self.methods.is_empty()).then(|| method_rule(&self.methods))];
        Ok(Router {
            entry_points: BTreeSet::from([self.entry_point.name.to_owned()]),
            rule: matchers.into_iter().flatten().reduce(|rule, matcher| format!("{rule} && {matcher}")).unwrap_or_else(|| path_rule(&prefix)),
            priority: 2 * ((specificity << 20) + prefix.len()) + usize::from(!self.methods.is_empty()),
            service,
            middlewares,
            tls: self.entry_point.terminates_tls.then_some(Tls { cert_resolver: None }),
            responding_timeouts: Some(RespondingTimeouts { read_timeout: Some("0ns".to_owned()) }),
        })
    }

    fn transport(&self) -> Transport {
        let limit = self.response_timeout.filter(|limit| !limit.is_zero()).and_then(|limit| i64::try_from(limit.as_nanos()).ok());
        let limits = ForwardingTimeouts { response_header: limit.map(|nanos| format!("{nanos}ns")), idle_connection: Some("1000000000ns".to_owned()) };
        Transport { max_idle_conns_per_host: u16::MAX.into(), forwarding_timeouts: Some(limits) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Routes {
    pub fn new<'route>(routes: impl IntoIterator<Item = Route<'route>>) -> Result<Self, RouteError> { routes.into_iter().try_fold(Self::default(), Self::with) }

    fn with(mut self, route: Route<'_>) -> Result<Self, RouteError> {
        let (name, hostname, transport) = (route.name(), route.hostname(), route.transport());
        let transport_name = route.identifier(&serde_json::to_vec(&transport)?);
        let headers = (!route.request_headers.is_empty()).then(|| format!("{name}_headers"));
        let router = route.router(name.clone(), headers.iter().cloned().collect())?;
        let duplicate = || RouteError::Duplicate { host: route.host.unwrap_or("any host").to_owned(), path: route.prefix().to_owned(), entry_point: route.entry_point.name.to_owned() };
        self.routers.try_insert(name.clone(), router).map_err(|_| duplicate())?;
        self.transports.insert(transport_name.clone(), transport);
        self.middlewares.extend(headers.map(|headers| (headers, Middleware::Headers { custom_request_headers: route.request_headers })));

        let balancer = |servers, health_check| Service::LoadBalancer { servers, servers_transport: Some(transport_name.clone()), health_check };
        let backends = route.backends.into_iter().map(|Backend { endpoint, probe }| (endpoint, probe)).collect::<BTreeMap<_, _>>();
        let servers = backends.into_iter().map(|(endpoint, probe)| (Server { url: format!("http://{endpoint}") }, probe.map(|probe| Health::new(probe, hostname.clone())))).collect::<Vec<_>>();
        let service = match servers.iter().map(|(_, health)| health).dedup().count() {
            0 | 1 => {
                let (servers, mut health): (Vec<_>, Vec<_>) = servers.into_iter().unzip();
                balancer(servers, health.pop().flatten())
            }
            _ => {
                let services = servers.into_iter().map(|(server, health)| {
                    let service = balancer(vec![server], health);
                    let child = format!("{name}_{}", hex::encode(Sha256::digest(serde_json::to_vec(&service)?)));
                    drop(self.services.insert(child.clone(), service));
                    Ok::<_, RouteError>(WeightedServer { name: child, weight: 1 })
                });
                Service::Weighted { services: services.collect::<Result<_, _>>()?, health_check: Some(WeightedHealth {}) }
            }
        };
        self.services.insert(name, service);
        Ok(self)
    }

    // --- [RELEASES]

    pub(super) fn revised(mut self, verified: Option<&Self>, revision: Option<&str>) -> Self {
        let Some(revision) = revision else { return self };
        let services = self.services.into_iter().map(|(name, service)| match self.routers.get_mut(&name) {
            Some(router) => {
                let unchanged = verified.and_then(|earlier| Some(&earlier.routers.get(&name)?.service).filter(|current| earlier.services.get(*current) == Some(&service)));
                router.service = unchanged.cloned().unwrap_or_else(|| format!("{name}_{revision}"));
                (router.service.clone(), service)
            }
            None => (name, service),
        });
        Self { services: services.collect(), ..self }
    }

    pub(super) fn reachable_at(mut self, next: &Self, interchangeable: &BTreeSet<String>, is_live: impl Fn(&str) -> bool) -> Self {
        let is_interchangeable = |router: &Router| !router.entry_points.is_empty() && router.entry_points.is_subset(interchangeable);
        let moved = next.routers.iter().filter(|(name, router)| !self.routers.contains_key(*name) && is_interchangeable(router) && is_live(name));
        let additional = moved.filter_map(|(name, router)| {
            let former = self.routers.values().find(|former| former.rule == router.rule && is_interchangeable(former))?;
            Some((name.clone(), Router { entry_points: router.entry_points.clone(), tls: router.tls.clone(), ..former.clone() }))
        });
        let additional = additional.collect::<Vec<_>>();
        self.routers.extend(additional);
        self
    }
}

#[must_use]
pub fn revision<'service>(route: &str, service: &'service str) -> Option<&'service str> { service.strip_prefix(route)?.strip_prefix('_') }
