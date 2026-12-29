use core::{
    fmt::Display,
    net::{IpAddr, SocketAddr},
    num::NonZero,
    time::Duration,
};
use std::collections::{BTreeMap, BTreeSet};

use hex::FromHex;
use itertools::Itertools;
use jiff::fmt::serde::unsigned_duration;
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_path_to_error::Track;
use sha2::{Digest, Sha256};
use url::{Host, Position, Url};

use super::{Route, RouteError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Document<R> {
    #[serde(skip_serializing_if = "Option::is_none")]
    http: Option<R>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routes {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub routers: BTreeMap<String, Router>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub middlewares: BTreeMap<String, Middleware>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, Service>,
    #[serde(rename = "serversTransports", skip_serializing_if = "BTreeMap::is_empty")]
    pub transports: BTreeMap<String, Transport>,
}

impl Routes {
    pub fn route(&mut self, host: &str, path: Option<&str>, entry_point: &str, terminates_tls: bool, response_timeout: Option<Duration>) -> Result<(String, String), RouteError> {
        let path = path.unwrap_or("/");
        (path.starts_with('/') && !path.contains(['?', '#'])).ok_or_else(|| RouteError::Path { host: host.to_owned(), path: path.to_owned() })?;
        let (name, normalized) = (normalize_hostname(host), normalize_path(path));
        let host_matcher = host_rule(&name);
        let identifier = |content: &[u8]| route_identifier(entry_point, &name, content);
        let limit = response_timeout.filter(|limit| !limit.is_zero()).and_then(|limit| i64::try_from(limit.as_nanos()).ok());
        let limits = ForwardingTimeouts { response_header: limit.map(|nanos| format!("{nanos}ns")), idle_connection: Some("1000000000ns".to_owned()) };
        let transport = Transport { max_idle_conns_per_host: u16::MAX.into(), forwarding_timeouts: Some(limits) };
        let (id, transport_id) = (identifier(&normalized), identifier(&serde_json::to_vec(&transport)?));
        let specificity = 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*."));
        self.routers
            .try_insert(id.clone(), Router {
                entry_points: BTreeSet::from([entry_point.to_owned()]),
                rule: match path {
                    "/" => host_matcher,
                    _ => format!("{host_matcher} && ({})", path_matchers(&normalized)),
                },
                priority: (specificity << 20) + normalized.len(),
                service: id.clone(),
                middlewares: Vec::new(),
                tls: terminates_tls.then_some(Tls { cert_resolver: None }),
                responding_timeouts: Some(RespondingTimeouts { read_timeout: Some("0ns".to_owned()) }),
            })
            .map_err(|_| RouteError::Duplicate { host: host.to_owned(), path: path.to_owned(), entry_point: entry_point.to_owned() })?;
        self.transports.insert(transport_id.clone(), transport);
        Ok((id, transport_id))
    }

    pub fn new<'routes, T: Display + Ord + 'routes>(routes: impl IntoIterator<Item = Route<'routes, T>>) -> Result<Self, RouteError> {
        let mut configuration = Self::default();
        routes.into_iter().try_for_each(|Route { host, path, entry_point, terminates_tls, backends, response_timeout, health }| {
            let (id, transport_id) = configuration.route(host, path, entry_point, terminates_tls, response_timeout)?;
            let upstreams = backends
                .iter()
                .map(|endpoint| {
                    let probe = health.map(|checks| checks.get(endpoint).ok_or_else(|| RouteError::MissingHealth(endpoint.to_string()))).transpose()?;
                    Ok::<_, RouteError>((Server { url: format!("http://{endpoint}") }, probe))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let balancing = |servers, health_check, transport| Service::LoadBalancer { servers, servers_transport: Some(transport), health_check };
            let service = match upstreams.iter().map(|(_, check)| *check).all_equal_value() {
                Ok(uniform) => balancing(upstreams.into_iter().map(|(server, _)| server).collect(), uniform.cloned(), transport_id),
                Err(_) => {
                    let services = upstreams
                        .into_iter()
                        .map(|(server, check)| {
                            let service = balancing(vec![server], check.cloned(), transport_id.clone());
                            let name = format!("{id}_{}", hex::encode(Sha256::digest(serde_json::to_vec(&service)?)));
                            drop(configuration.services.insert(name.clone(), service));
                            Ok::<_, RouteError>(WeightedServer { name, weight: 1 })
                        })
                        .collect::<Result<_, _>>()?;
                    Service::Weighted { services, health_check: Some(WeightedHealth {}) }
                }
            };
            configuration.services.insert(id, service);
            Ok::<_, RouteError>(())
        })?;
        Ok(configuration)
    }

    // --- [HANDOVER]

    #[must_use]
    pub fn with_additional_entry_points<'entry>(mut self, next: &Self, entries: impl IntoIterator<Item = &'entry str>) -> Self {
        let entries = entries.into_iter().collect::<BTreeSet<_>>();
        let eligible = |router: &Router| !router.entry_points.is_empty() && router.entry_points.iter().all(|entry| entries.contains(entry.as_str()));
        let additional = next
            .routers
            .iter()
            .filter(|(id, router)| !self.routers.contains_key(*id) && eligible(router))
            .filter_map(|(id, router)| {
                let previous = self.routers.values().find(|previous| previous.rule == router.rule && eligible(previous))?;
                Some((id.clone(), Router { entry_points: router.entry_points.clone(), tls: router.tls.clone(), ..previous.clone() }))
            })
            .collect::<Vec<_>>();
        self.routers.extend(additional);
        self
    }

    pub fn with_upstreams(mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<Self, RouteError> {
        let servers = self.services.values_mut().filter_map(|service| match service {
            Service::LoadBalancer { servers, .. } => Some(servers),
            Service::Weighted { .. } => None,
        });
        servers.flatten().try_for_each(|server| server.replace_address(addresses))?;
        Ok(self)
    }

    // --- [BACKENDS]

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().flat_map(Service::upstreams) }

    pub fn endpoints(&self) -> impl Iterator<Item = Endpoint> + '_ { self.services.values().flat_map(Service::endpoints) }

    pub fn health_targets(&self) -> impl Iterator<Item = (Endpoint, &Health)> {
        let active = self.services.values().filter_map(|service| match service {
            Service::LoadBalancer { health_check: Some(health), .. } => Some((service, health)),
            Service::LoadBalancer { health_check: None, .. } | Service::Weighted { .. } => None,
        });
        active.flat_map(|(service, health)| service.endpoints().map(move |endpoint| (endpoint, health)))
    }

    #[must_use]
    pub fn health(&self, router: &str, backend: &Endpoint) -> Option<&Health> {
        let url = format!("http://{backend}");
        match self.services.get(&self.routers.get(router)?.service)? {
            service @ Service::LoadBalancer { .. } => service.health(&url),
            Service::Weighted { services, .. } => services.iter().find_map(|child| self.services.get(&child.name)?.health(&url)),
        }
    }

    // --- [FILES]

    pub fn read(file: &[u8]) -> Result<Self, RouteError> { Ok(decode::<Document<Self>>(file)?.http.unwrap_or_default()) }

    pub fn render(&self) -> Result<Vec<u8>, RouteError> {
        let document = Document { http: Some(self).filter(|routes| **routes != Self::default()) };
        Ok(serde_json::to_string(&document)?.replace("{{", r"{\u007b").into_bytes())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Router {
    pub entry_points: BTreeSet<String>,
    pub rule: String,
    pub priority: usize,
    pub service: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub middlewares: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<Tls>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub responding_timeouts: Option<RespondingTimeouts>,
}

impl Router {
    #[must_use]
    pub fn identifier(entry_point: &str, host: &str, path: Option<&str>) -> String { route_identifier(entry_point, &normalize_hostname(host), &normalize_path(path.unwrap_or("/"))) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RespondingTimeouts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_timeout: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_resolver: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
#[non_exhaustive]
pub enum Middleware {
    Headers { custom_request_headers: BTreeMap<String, String> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
#[non_exhaustive]
pub enum Service {
    LoadBalancer {
        #[serde(default)]
        servers: Vec<Server>,
        #[serde(skip_serializing_if = "Option::is_none")]
        servers_transport: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        health_check: Option<Health>,
    },
    Weighted {
        services: Vec<WeightedServer>,
        #[serde(skip_serializing_if = "Option::is_none")]
        health_check: Option<WeightedHealth>,
    },
}

impl Service {
    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.endpoints().filter_map(|endpoint| match endpoint {
            Endpoint::Socket(socket) => Some(socket),
            Endpoint::Name { .. } => None,
        })
    }

    pub(super) fn endpoints(&self) -> impl Iterator<Item = Endpoint> + '_ {
        let servers = match self {
            Self::LoadBalancer { servers, .. } => servers.as_slice(),
            Self::Weighted { .. } => &[],
        };
        servers.iter().filter_map(|server| server.endpoint().map(|(_, endpoint)| endpoint))
    }

    fn health(&self, url: &str) -> Option<&Health> {
        match self {
            Self::LoadBalancer { servers, health_check, .. } => health_check.as_ref().filter(|_| servers.iter().any(|server| server.url == url)),
            Self::Weighted { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeightedServer {
    pub name: String,
    pub weight: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[expect(clippy::empty_structs_with_brackets, reason = "Traefik enables health propagation with an empty JSON object")]
pub struct WeightedHealth {}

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

impl Display for Endpoint {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Socket(socket) => Display::fmt(socket, out),
            Self::Name { host, port } => write!(out, "{host}:{port}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub url: String,
}

impl Server {
    fn endpoint(&self) -> Option<(Url, Endpoint)> {
        let url = Url::parse(&self.url).ok()?;
        let port = NonZero::new(url.port_or_known_default()?)?;
        let endpoint = match url.host()? {
            Host::Ipv4(address) => Endpoint::Socket((address, port.get()).into()),
            Host::Ipv6(address) => Endpoint::Socket((address, port.get()).into()),
            Host::Domain(host) => host.parse::<IpAddr>().map_or_else(|_| Endpoint::Name { host: host.to_owned(), port }, |ip| Endpoint::Socket((ip, port.get()).into())),
        };
        Some((url, endpoint))
    }

    fn replace_address(&mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<(), RouteError> {
        let moved = self.endpoint().and_then(|(url, endpoint)| {
            let target = match &url[Position::AfterPort..] {
                "/" => "",
                target => target,
            };
            match endpoint {
                Endpoint::Socket(prior) => Some(format!("{}{}{target}", &url[..Position::BeforeHost], addresses.get(&prior)?)),
                Endpoint::Name { .. } => None,
            }
        });
        self.url = moved.ok_or_else(|| RouteError::Upstream(self.url.clone()))?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Health {
    pub path: String,
    pub hostname: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(serialize_with = "Health::duration", deserialize_with = "unsigned_duration::required::deserialize")]
    interval: Duration,
    #[serde(serialize_with = "Health::duration", deserialize_with = "unsigned_duration::required::deserialize")]
    timeout: Duration,
    follow_redirects: bool,
}

impl Health {
    #[must_use]
    pub fn http(hostname: String, path: String, interval: Duration, timeout: Duration, status: Option<u16>) -> Self {
        Self { path, hostname, status: status.filter(|code| *code > 0), interval, timeout, follow_redirects: false }
    }

    fn duration<S: Serializer>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&format_args!("{}ns", value.as_nanos())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transport {
    pub max_idle_conns_per_host: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forwarding_timeouts: Option<ForwardingTimeouts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardingTimeouts {
    #[serde(rename = "responseHeaderTimeout", skip_serializing_if = "Option::is_none")]
    pub response_header: Option<String>,
    #[serde(rename = "idleConnTimeout", skip_serializing_if = "Option::is_none")]
    pub idle_connection: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RULES]

fn route_identifier(entry: &str, host: &str, normalized: &[u8]) -> String { format!("{entry}_{host}_{}", hex::encode(Sha256::digest(normalized))) }

fn literal(value: &[u8]) -> String { format!("\"{}\"", value.escape_ascii()).replace(r"\'", "'") }

pub(super) fn normalize_hostname(host: &str) -> String {
    match Host::parse(host) {
        Ok(Host::Ipv6(address)) => address.to_string(),
        Ok(host) => host.to_string(),
        Err(_) => host.to_owned(),
    }
}

pub(super) fn host_rule(host: &str) -> String { format!("Host({})", literal(host.as_bytes())) }

fn normalize_path(path: &str) -> Vec<u8> {
    let mut components = path.split('%');
    let first = components.next().unwrap_or_default();
    let decoded = components.flat_map(|part| match part.split_at_checked(2).and_then(|(digits, rest)| Some((<[u8; 1]>::from_hex(digits).ok()?, rest))) {
        Some(([byte], rest)) if b":/?#[]@!$&'()*+,;=%".contains(&byte) => format!("%{byte:02X}{rest}").into_bytes(),
        Some((byte, rest)) => [byte.as_slice(), rest.as_bytes()].concat(),
        None => format!("%25{part}").into_bytes(),
    });
    first.bytes().chain(decoded).collect()
}

#[must_use]
pub fn segment_rule(path: &str) -> String { path_matchers(&normalize_path(path)) }

fn path_matchers(path: &[u8]) -> String {
    match path {
        [.., b'/'] => format!("PathPrefix({})", literal(path)),
        exact => format!("Path({}) || PathPrefix({})", literal(exact), literal(&[exact, b"/"].concat())),
    }
}

// --- [DECODING]

pub(super) fn decode<T: DeserializeOwned>(answer: &[u8]) -> Result<T, RouteError> {
    let mut json = serde_json::Deserializer::from_slice(answer);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}
