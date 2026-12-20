use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use url::{Host, Url};
use zirbana_document::names::{Domain, Name};
use zirbana_document::process::HttpPath;

use crate::error::ShareFailure;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Configuration<Http> {
    #[serde(skip_serializing_if = "Option::is_none")]
    http: Option<Http>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Http {
    #[serde(default)]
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
    entry_points: BTreeSet<String>,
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
    #[serde(default)]
    servers: Vec<Server>,
    #[serde(skip_serializing_if = "Option::is_none")]
    servers_transport: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Server {
    url: String,
}

impl Server {
    fn endpoint(&self) -> Option<(Url, SocketAddr)> {
        let url = Url::parse(&self.url).ok()?;
        let address = match url.host()? {
            Host::Ipv4(host) => Some(IpAddr::V4(host)),
            Host::Ipv6(host) => Some(IpAddr::V6(host)),
            Host::Domain(_) => None,
        }?;
        let port = url.port_or_known_default()?;
        Some((url, SocketAddr::new(address, port)))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transport {
    max_idle_conns_per_host: isize,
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
    #[must_use]
    pub fn routes_host(&self, entry_point: &str, host: &Domain) -> bool {
        let prefix = router_prefix(entry_point, host);
        self.routers.iter().any(|(id, active)| id.ends_with("@file") && id.starts_with(&prefix) && active.status == Status::Enabled)
    }

    fn routes_match(&self, expected: &BTreeMap<String, Router>, owns: impl Fn(&str) -> bool) -> bool {
        self.routers.keys().filter(|id| id.strip_suffix("@file").is_some_and(&owns)).count() == expected.len()
            && expected.iter().all(|(id, router)| {
                self.routers.get(&format!("{id}@file")).is_some_and(|active| {
                    let live = &active.router;
                    active.status == Status::Enabled
                        && active.using == router.entry_points
                        && live.rule == router.rule
                        && live.priority == router.priority
                        && live.tls == router.tls
                        && live.middlewares.iter().map(|name| local_name(name)).eq(router.middlewares.iter().map(String::as_str))
                        && local_name(&live.service) == router.service
                })
            })
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.services.iter().filter(|(id, _)| id.ends_with("@file")).filter_map(|(_, active)| active.load_balancer.as_ref()).flat_map(LoadBalancer::upstreams)
    }
}

impl Routes {
    pub fn read(configuration: &[u8]) -> Result<Self, ShareFailure> {
        let Configuration { http } = toml::from_str::<Configuration<Http>>(core::str::from_utf8(configuration)?)?;
        Ok(Self(http.unwrap_or_default()))
    }

    pub fn rebound(mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<Self, ShareFailure> {
        self.0.services.values_mut().flat_map(|service| &mut service.load_balancer.servers).try_for_each(|server| {
            let (mut url, prior) = server.endpoint().ok_or_else(|| ShareFailure::RouteUpstream(server.url.clone()))?;
            let current = addresses.get(&prior).ok_or(ShareFailure::RouteUnbound(prior))?;
            url.set_ip_host(current.ip()).and_then(|()| url.set_port(Some(current.port()))).map_err(|()| ShareFailure::RouteUpstream(server.url.clone()))?;
            server.url = match (url.scheme(), url.path(), url.query(), url.fragment()) {
                ("http", "/", None, None) if url.username().is_empty() && url.password().is_none() => format!("http://{current}"),
                _ => url.into(),
            };
            Ok::<_, ShareFailure>(())
        })?;
        Ok(self)
    }

    pub fn new<'routes>(routes: impl IntoIterator<Item = Route<'routes>>) -> Result<Self, ShareFailure> {
        let mut http = Http::default();
        for Route { host, path, listener, backends, response_timeout } in routes {
            let (entry_point, tls) = match listener {
                Listener::Http { entry_point } => (entry_point, None),
                Listener::Https { entry_point, resolver } => (entry_point, Some(Tls { cert_resolver: resolver.to_owned() })),
            };
            let path = path.map_or("/", AsRef::as_ref);
            (!path.contains('?')).then_some(()).ok_or_else(|| ShareFailure::RouteQuery { host: host.to_string(), path: path.to_owned() })?;
            let host_match = literal(host.as_ref())?;
            let scoped = match path {
                "/" => String::new(),
                path if path.ends_with('/') => format!(" && PathPrefix({})", literal(path)?),
                path => format!(" && ({})", path_rule(path, literal)?),
            };
            let mut id = router_prefix(entry_point, host);
            id.push_str(&hex::encode(hmac_sha256::Hash::hash(path.as_bytes())));
            let routing =
                Router { entry_points: BTreeSet::from([entry_point.to_owned()]), rule: format!("Host({host_match}){scoped}"), priority: path.len(), service: id.clone(), middlewares: Vec::new(), tls };
            http.routers.insert(id.clone(), routing).is_none().then_some(()).ok_or_else(|| ShareFailure::RouteDuplicate {
                host: host.to_string(),
                path: path.to_owned(),
                entry_point: entry_point.to_owned(),
            })?;
            let time = response_timeout.map(|timeout| i64::try_from(timeout.as_nanos()).map_err(|_| ShareFailure::RouteTimeout(timeout)).map(|nanos| format!("{nanos}ns"))).transpose()?;
            let transport = Transport { max_idle_conns_per_host: -1, forwarding_timeouts: Timeouts { response_header_timeout: time } };
            let transport_id = format!("{id}-{}", hex::encode(hmac_sha256::Hash::hash(serde_json::to_vec(&transport)?.as_slice())));
            let servers = backends.iter().map(|endpoint| Server { url: format!("http://{endpoint}") }).collect();
            let load_balancer = LoadBalancer { servers, servers_transport: Some(transport_id.clone()) };
            http.transports.insert(transport_id, transport);
            http.services.insert(id, Service { load_balancer });
        }
        Ok(Self(http))
    }

    pub fn configuration(&self) -> Result<Vec<u8>, ShareFailure> { render(Some(&self.0)) }

    #[must_use]
    pub fn loaded(&self, observed: &Observed) -> bool {
        let Http { routers, services, .. } = &self.0;
        observed.routes_match(routers, |_| true)
            && observed.services.keys().filter(|id| id.ends_with("@file")).count() == services.len()
            && services.iter().all(|(id, service)| {
                observed.services.get(&format!("{id}@file")).is_some_and(|active| {
                    active.status == Status::Enabled
                        && active.load_balancer.as_ref().is_some_and(|pool| {
                            pool.servers == service.load_balancer.servers && pool.servers_transport.as_deref().map(local_name) == service.load_balancer.servers_transport.as_deref()
                        })
                })
            })
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.0.services.values().flat_map(|service| service.load_balancer.upstreams()) }
}

fn router_prefix(entry_point: &str, host: &Domain) -> String { format!("{entry_point}_{host}_") }

fn local_name(name: &str) -> &str { name.strip_suffix("@file").unwrap_or(name) }

impl LoadBalancer {
    fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.servers.iter().filter_map(|server| server.endpoint().map(|(_, socket)| socket)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Routes {
    pub fn buckets<'route>(unlocked: impl IntoIterator<Item = (&'route Name, &'route str)>) -> Result<Self, ShareFailure> {
        let routers = unlocked
            .into_iter()
            .map(|(front, bucket)| {
                let front = front.to_string();
                let rule = path_rule(&format!("/{bucket}"), |value| if value.contains(['`', '\r', '\n', '{', '}']) { literal(value) } else { Ok(format!("`{value}`")) })?;
                Ok((format!("{front}_bucket_{bucket}"), Router { entry_points: BTreeSet::from([front.clone()]), rule, priority: 3, service: front, middlewares: Vec::new(), tls: None }))
            })
            .collect::<Result<_, ShareFailure>>()?;
        Ok(Self(Http { routers, ..Http::default() }))
    }

    pub fn changed(&self, previous: Option<&[u8]>) -> Result<Option<Vec<u8>>, ShareFailure> {
        let Http { routers, middlewares, services, transports } = &self.0;
        let http = (!(routers.is_empty() && middlewares.is_empty() && services.is_empty() && transports.is_empty())).then_some(&self.0);
        let rendered = render(http)?;
        Ok((previous != Some(rendered.as_slice())).then_some(rendered))
    }

    #[must_use]
    pub fn buckets_loaded(&self, observed: &Observed) -> bool { observed.routes_match(&self.0.routers, |id| id.contains("_bucket_")) }
}

pub fn fronted<'front>(fronts: impl IntoIterator<Item = (&'front Name, NonZero<u16>, NonZero<u16>)>) -> Result<(Vec<String>, Vec<u8>), ShareFailure> {
    let parts = fronts.into_iter().map(|(name, listen, upstream)| {
        let (entry, writing) = (format!("--entryPoints.{name}"), format!("{name}_writes"));
        let flags = [format!("{entry}.address=:{listen}"), format!("{entry}.http.sanitizePath=false"), format!("{entry}.transport.respondingTimeouts.readTimeout=0s")];
        let every = Router { entry_points: BTreeSet::from([name.to_string()]), rule: "PathPrefix(`/`)".to_owned(), priority: 1, service: name.to_string(), middlewares: Vec::new(), tls: None };
        let writes = Router {
            entry_points: BTreeSet::from([name.to_string()]),
            rule: "Method(`PUT`) || Method(`POST`)".to_owned(),
            priority: 2,
            service: name.to_string(),
            middlewares: vec![writing.clone()],
            tls: None,
        };
        let middleware = (writing.clone(), Middleware { headers: Headers { custom_request_headers: BTreeMap::from([("If-None-Match".to_owned(), "*".to_owned())]) } });
        let service = (name.to_string(), Service { load_balancer: LoadBalancer { servers: vec![Server { url: format!("http://{name}:{upstream}") }], servers_transport: None } });
        (flags, [(name.to_string(), every), (writing, writes)], middleware, service)
    });
    let (flags, routers, middlewares, services): (Vec<_>, Vec<_>, _, _) = parts.multiunzip();
    let http = Http { routers: routers.into_iter().flatten().collect(), middlewares, services, ..Http::default() };
    Ok((flags.into_iter().flatten().collect(), render(Some(&http))?))
}

fn render(http: Option<&Http>) -> Result<Vec<u8>, ShareFailure> { Ok(toml::to_string(&Configuration { http })?.into_bytes()) }

fn literal(value: &str) -> Result<String, ShareFailure> { Ok(serde_json::to_string(value)?.replace('{', r"\u007b").replace('}', r"\u007d")) }

fn path_rule(path: &str, quote: impl Fn(&str) -> Result<String, ShareFailure>) -> Result<String, ShareFailure> { Ok(format!("Path({}) || PathPrefix({})", quote(path)?, quote(&format!("{path}/"))?)) }

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Certificate {
    name: String,
    #[serde(default)]
    sans: BTreeSet<String>,
    not_before: Timestamp,
    not_after: Timestamp,
}

impl Certificate {
    pub fn cover<'name>(certificates: Vec<Self>, names: impl IntoIterator<Item = &'name Domain>, now: Timestamp) -> Option<BTreeMap<String, String>> {
        let available = certificates
            .into_iter()
            .filter(|certificate| (certificate.not_before..certificate.not_after).contains(&now))
            .flat_map(|certificate| certificate.sans.into_iter().map(move |name| (name, (certificate.not_after, certificate.name.clone()))))
            .into_grouping_map()
            .max_by(|_, left, right| left.cmp(right));
        names.into_iter().map(|name| available.get_key_value(name.as_ref()).map(|(host, (_, receipt))| (host.clone(), receipt.clone()))).collect()
    }
}
