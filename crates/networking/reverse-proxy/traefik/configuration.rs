use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet};

use hex::FromHex;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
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
    pub fn new<'routes>(routes: impl IntoIterator<Item = Route<'routes>>) -> Result<Self, RouteError> {
        routes.into_iter().try_fold(Self::default(), |mut configuration, Route { host, path, entry_point, terminates_tls, backends, response_timeout }| {
            let path = path.unwrap_or("/");
            (path.starts_with('/') && !path.contains(['?', '#'])).ok_or_else(|| RouteError::Path { host: host.to_owned(), path: path.to_owned() })?;
            let (name, normalized) = (normalize_hostname(host), normalize_path(path));
            let host_matcher = host_rule(&name);
            let identifier = |content: &[u8]| format!("{entry_point}_{name}_{}", hex::encode(Sha256::digest(content)));
            let limit = response_timeout.filter(|limit| !limit.is_zero()).and_then(|limit| i64::try_from(limit.as_nanos()).ok());
            let limits = ForwardingTimeouts { response_header: limit.map(|nanos| format!("{nanos}ns")), idle_connection: Some("1000000000ns".to_owned()) };
            let transport = Transport { max_idle_conns_per_host: u16::MAX.into(), forwarding_timeouts: Some(limits) };
            let (id, transport_id) = (identifier(&normalized), identifier(&serde_json::to_vec(&transport)?));
            let specificity = 2 * name.trim_start_matches('*').len() + usize::from(name.starts_with("*."));
            let earlier = configuration.routers.insert(id.clone(), Router {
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
            });
            earlier.is_none().ok_or_else(|| RouteError::Duplicate { host: host.to_owned(), path: path.to_owned(), entry_point: entry_point.to_owned() })?;
            let servers = backends.iter().map(|endpoint| Server { url: format!("http://{endpoint}") }).collect();
            configuration.services.insert(id, Service::LoadBalancer { servers, servers_transport: Some(transport_id.clone()) });
            configuration.transports.insert(transport_id, transport);
            Ok(configuration)
        })
    }

    #[must_use]
    pub fn with_additional_entry_points(mut self, next: &Self) -> Self {
        let additional = next
            .routers
            .iter()
            .filter(|(id, _)| !self.routers.contains_key(*id))
            .filter_map(|(id, router)| {
                let previous = self.routers.values().find(|previous| previous.rule == router.rule)?;
                Some((id.clone(), Router { service: previous.service.clone(), ..router.clone() }))
            })
            .collect::<Vec<_>>();
        self.routers.extend(additional);
        self
    }

    pub fn with_upstreams(mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<Self, RouteError> {
        self.services.values_mut().flat_map(|Service::LoadBalancer { servers, .. }| servers).try_for_each(|server| server.replace_address(addresses))?;
        Ok(self)
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().flat_map(Service::upstreams) }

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
    },
}

impl Service {
    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        let Self::LoadBalancer { servers, .. } = self;
        servers.iter().filter_map(|server| server.endpoint().map(|(_, socket)| socket))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub url: String,
}

impl Server {
    fn endpoint(&self) -> Option<(Url, SocketAddr)> {
        let url = Url::parse(&self.url).ok()?;
        let address = match url.host()? {
            Host::Ipv4(address) => address.into(),
            Host::Ipv6(address) => address.into(),
            Host::Domain(domain) => domain.parse().ok()?,
        };
        let socket = SocketAddr::new(address, url.port_or_known_default()?);
        Some((url, socket))
    }

    fn replace_address(&mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<(), RouteError> {
        let moved = self.endpoint().and_then(|(url, prior)| {
            let target = match &url[Position::AfterPort..] {
                "/" => "",
                target => target,
            };
            Some(format!("{}{}{target}", &url[..Position::BeforeHost], addresses.get(&prior)?))
        });
        self.url = moved.ok_or_else(|| RouteError::Upstream(self.url.clone()))?;
        Ok(())
    }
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
