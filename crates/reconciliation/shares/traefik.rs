use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use zirbana_document::catalog::traefik::{FRONTS, USER};
use zirbana_document::catalog::Upload;
use zirbana_document::names::{Domain, Name};
use zirbana_document::process::HttpPath;

use crate::error::SharesError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Configuration<Http> {
    #[serde(skip_serializing_if = "Option::is_none")]
    http: Option<Http>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Http {
    routers: BTreeMap<String, Router>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    middlewares: BTreeMap<String, Middleware>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    services: BTreeMap<String, Service>,
    #[serde(default, rename = "serversTransports", skip_serializing_if = "BTreeMap::is_empty")]
    transports: BTreeMap<String, Transport>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Router {
    #[serde(default)]
    entry_points: Vec<String>,
    #[serde(default)]
    rule: String,
    #[serde(default)]
    priority: usize,
    #[serde(default)]
    service: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    middlewares: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tls: Option<Tls>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tls {
    #[serde(default)]
    cert_resolver: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Middleware {
    headers: Headers,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Headers {
    custom_request_headers: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Service {
    load_balancer: LoadBalancer,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadBalancer {
    servers: Vec<Server>,
    #[serde(skip_serializing_if = "Option::is_none")]
    servers_transport: Option<String>,
}

impl LoadBalancer {
    fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.servers.iter().filter_map(|server| server.url.strip_prefix("http://")?.parse().ok()) }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Server {
    url: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transport {
    max_idle_conns_per_host: i8,
    forwarding_timeouts: Timeouts,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Timeouts {
    #[serde(skip_serializing_if = "Option::is_none")]
    response_header_timeout: Option<String>,
}

// --- [INGRESS] -------------------------------------------------------------------------

#[derive(Debug)]
pub struct Route<'route> {
    pub host: &'route Domain,
    pub path: Option<&'route HttpPath>,
    pub listener: Listener<'route>,
    pub backends: &'route NEBTreeSet<SocketAddr>,
    pub response_timeout: Option<Duration>,
}

#[derive(Debug, Clone, Copy)]
pub enum Listener<'names> {
    Http { entry_point: &'names str },
    Https { entry_point: &'names str, resolver: &'names str },
}

#[derive(Debug)]
pub struct Routes(Http);

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("HTTP route for {host}{path} contains a query")]
    Query { host: String, path: String },
    #[error("HTTP route for {host}{path} appears more than once on {entry_point}")]
    Duplicate { host: String, path: String, entry_point: String },
    #[error("response timeout {0:?} cannot be represented by Traefik")]
    Timeout(Duration),
    #[error("Traefik upstream {0} does not name an HTTP socket")]
    NotSocket(String),
    #[error("Traefik upstream {0} has no retained backend identity")]
    Unbound(SocketAddr),
    #[error(transparent)]
    Encode(#[from] toml::ser::Error),
    #[error(transparent)]
    Decode(#[from] toml::de::Error),
    #[error(transparent)]
    Text(#[from] core::str::Utf8Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Deserialize)]
pub struct Observed {
    #[serde(default)]
    routers: BTreeMap<String, ActiveRouter>,
    #[serde(default)]
    services: BTreeMap<String, ActiveService>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveRouter {
    #[serde(flatten)]
    router: Router,
    #[serde(default)]
    using: BTreeSet<String>,
    #[serde(default)]
    status: Status,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActiveService {
    load_balancer: Option<LoadBalancer>,
    #[serde(default)]
    status: Status,
}

#[derive(Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Enabled,
    #[default]
    #[serde(other)]
    Unavailable,
}

impl Observed {
    pub fn routes_host(&self, entry_point: &str, host: &Domain) -> bool {
        let prefix = router_prefix(entry_point, host);
        self.routers.keys().any(|id| id.ends_with("@file") && id.starts_with(&prefix))
    }

    fn routes_match(&self, expected: &BTreeMap<String, Router>, owns: impl Fn(&str) -> bool) -> bool {
        self.routers.keys().filter(|id| id.strip_suffix("@file").is_some_and(&owns)).count() == expected.len()
            && expected.iter().all(|(id, router)| {
                self.routers.get(&format!("{id}@file")).is_some_and(|active| {
                    let live = &active.router;
                    active.status == Status::Enabled
                        && active.using.iter().eq(&router.entry_points)
                        && live.rule == router.rule
                        && live.priority == router.priority
                        && live.tls == router.tls
                        && live.middlewares == router.middlewares
                        && live.service.strip_suffix("@file").unwrap_or(&live.service) == router.service
                })
            })
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.services.iter().filter(|(id, _)| id.ends_with("@file")).filter_map(|(_, active)| active.load_balancer.as_ref()).flat_map(LoadBalancer::upstreams)
    }
}

impl Routes {
    pub fn read(configuration: &[u8]) -> Result<Self, RouteError> {
        let Configuration { http } = toml::from_str::<Configuration<Http>>(core::str::from_utf8(configuration)?)?;
        Ok(Self(http.unwrap_or_default()))
    }

    pub fn rebound(mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<Self, RouteError> {
        self.0.services.values_mut().flat_map(|service| &mut service.load_balancer.servers).try_for_each(|server| {
            let prior = server.url.strip_prefix("http://").and_then(|url| url.parse::<SocketAddr>().ok()).ok_or_else(|| RouteError::NotSocket(server.url.clone()))?;
            let current = addresses.get(&prior).ok_or(RouteError::Unbound(prior))?;
            server.url = format!("http://{current}");
            Ok::<_, RouteError>(())
        })?;
        Ok(self)
    }

    pub fn new<'routes>(routes: impl IntoIterator<Item = Route<'routes>>) -> Result<Self, RouteError> {
        let mut http = Http::default();
        for Route { host, path, listener, backends, response_timeout } in routes {
            let (entry_point, tls) = match listener {
                Listener::Http { entry_point } => (entry_point, None),
                Listener::Https { entry_point, resolver } => (entry_point, Some(Tls { cert_resolver: resolver.to_owned() })),
            };
            let path = path.map_or("/", AsRef::as_ref);
            (!path.contains('?')).then_some(()).ok_or_else(|| RouteError::Query { host: host.to_string(), path: path.to_owned() })?;
            let quote = |part: &str| serde_json::to_string(part).map(|quoted| quoted.replace('{', r"\u007b").replace('}', r"\u007d"));
            let host_match = serde_json::to_string(host.as_ref())?;
            let scoped = match path {
                "/" => String::new(),
                path if path.ends_with('/') => format!(" && PathPrefix({})", quote(path)?),
                path => format!(" && (Path({}) || PathPrefix({}))", quote(path)?, quote(&format!("{path}/"))?),
            };
            let id = router_prefix(entry_point, host) + &hex::encode(hmac_sha256::Hash::hash(path.as_bytes()));
            let router = Router { entry_points: vec![entry_point.to_owned()], rule: format!("Host({host_match}){scoped}"), priority: path.len(), service: id.clone(), middlewares: Vec::new(), tls };
            http.routers.insert(id.clone(), router).is_none().then_some(()).ok_or_else(|| RouteError::Duplicate {
                host: host.to_string(),
                path: path.to_owned(),
                entry_point: entry_point.to_owned(),
            })?;
            let time = response_timeout.map(|timeout| i64::try_from(timeout.as_nanos()).map_err(|_| RouteError::Timeout(timeout)).map(|nanos| format!("{nanos}ns"))).transpose()?;
            let transport = Transport { max_idle_conns_per_host: -1, forwarding_timeouts: Timeouts { response_header_timeout: time } };
            let transport_id = format!("{id}-{}", hex::encode(hmac_sha256::Hash::hash(serde_json::to_vec(&transport)?.as_slice())));
            let servers = backends.iter().map(|endpoint| Server { url: format!("http://{endpoint}") }).collect();
            let load_balancer = LoadBalancer { servers, servers_transport: Some(transport_id.clone()) };
            http.transports.insert(transport_id, transport);
            http.services.insert(id, Service { load_balancer });
        }
        Ok(Self(http))
    }

    pub fn configuration(&self) -> Result<Vec<u8>, RouteError> { Ok(toml::to_string(&Configuration { http: Some(&self.0) })?.into_bytes()) }

    pub fn loaded(&self, observed: &Observed) -> bool {
        let Http { routers, services, .. } = &self.0;
        observed.routes_match(routers, |_| true)
            && services.iter().all(|(id, service)| {
                observed.services.get(&format!("{id}@file")).is_some_and(|active| {
                    active.status == Status::Enabled
                        && active.load_balancer.as_ref().is_some_and(|pool| {
                            pool.servers == service.load_balancer.servers
                                && pool.servers_transport.as_deref().map(|name| name.strip_suffix("@file").unwrap_or(name)) == service.load_balancer.servers_transport.as_deref()
                        })
                })
            })
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.0.services.values().flat_map(|service| service.load_balancer.upstreams()) }
}

fn router_prefix(entry_point: &str, host: &Domain) -> String { format!("{entry_point}_{host}_") }

// --- [OPERATIONS] ----------------------------------------------------------------------

#[derive(Debug)]
pub struct BucketRoutes(Http);

impl BucketRoutes {
    #[must_use]
    pub fn new<'route>(unlocked: impl IntoIterator<Item = (&'route Name, &'route str)>) -> Self {
        let routers = unlocked.into_iter().map(|(front, bucket)| {
            let front = front.to_string();
            let rule = format!("Path(`/{bucket}`) || PathPrefix(`/{bucket}/`)");
            (format!("{front}_bucket_{bucket}"), Router { entry_points: vec![front.clone()], rule, priority: 3, service: front, middlewares: Vec::new(), tls: None })
        }).collect();
        Self(Http { routers, ..Http::default() })
    }

    pub fn configuration(&self, previous: Option<&[u8]>) -> Result<Option<Vec<u8>>, SharesError> {
        let http = (!self.0.routers.is_empty()).then_some(&self.0);
        let rendered = toml::to_string(&Configuration { http })?.into_bytes();
        Ok((previous != Some(rendered.as_slice())).then_some(rendered))
    }

    #[must_use]
    pub fn loaded(&self, observed: &Observed, listeners: &[Name]) -> bool {
        let prefixes = listeners.iter().map(|name| format!("{name}_bucket_")).collect::<Vec<_>>();
        observed.routes_match(&self.0.routers, |id| prefixes.iter().any(|prefix| id.starts_with(prefix)))
    }
}

pub fn fronted<'front>(fronts: impl IntoIterator<Item = (&'front Name, NonZero<u16>, NonZero<u16>)>) -> Result<(Vec<String>, Upload), SharesError> {
    let parts = fronts.into_iter().map(|(name, listen, upstream)| {
        let (entry, writing) = (format!("--entryPoints.{name}"), format!("{name}_writes"));
        let flags = [format!("{entry}.address=:{listen}"), format!("{entry}.http.sanitizePath=false"), format!("{entry}.transport.respondingTimeouts.readTimeout=0s")];
        let every = Router { entry_points: vec![name.to_string()], rule: "PathPrefix(`/`)".to_owned(), priority: 1, service: name.to_string(), middlewares: Vec::new(), tls: None };
        let writes =
            Router { entry_points: vec![name.to_string()], rule: "Method(`PUT`) || Method(`POST`)".to_owned(), priority: 2, service: name.to_string(), middlewares: vec![writing.clone()], tls: None };
        let middleware = (writing.clone(), Middleware { headers: Headers { custom_request_headers: BTreeMap::from([("If-None-Match".to_owned(), "*".to_owned())]) } });
        let service = (name.to_string(), Service { load_balancer: LoadBalancer { servers: vec![Server { url: format!("http://{name}:{upstream}") }], servers_transport: None } });
        (flags, [(name.to_string(), every), (writing, writes)], middleware, service)
    });
    let (flags, routers, middlewares, services): (Vec<_>, Vec<_>, _, _) = parts.multiunzip();
    let http = Http { routers: routers.into_iter().flatten().collect(), middlewares, services, ..Http::default() };
    let written = toml::to_string(&Configuration { http: Some(&http) })?;
    Ok((flags.into_iter().flatten().collect(), Upload { path: FRONTS, uid: USER.0, gid: USER.1, bytes: written.into_bytes().into() }))
}
