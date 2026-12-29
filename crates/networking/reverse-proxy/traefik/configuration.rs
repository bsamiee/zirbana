use core::{net::IpAddr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use hex::FromHex;
use http::{Method, StatusCode};
use itertools::Itertools;
use jiff::fmt::serde::unsigned_duration;
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_path_to_error::Track;
use sha2::{Digest, Sha256};
use url::{Host, Url};

use super::RouteError;
use super::health::{Expected, HealthRequest, Probe};
use super::routes::Endpoint;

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
    pub(super) routers: BTreeMap<String, Router>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) middlewares: BTreeMap<String, Middleware>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) services: BTreeMap<String, Service>,
    #[serde(rename = "serversTransports", skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) transports: BTreeMap<String, Transport>,
}

impl Routes {
    #[must_use]
    pub fn is_empty(&self) -> bool { *self == Self::default() }

    pub(super) fn names(&self) -> impl Iterator<Item = &String> { self.routers.keys() }

    // --- [BACKENDS]

    pub(super) fn endpoints(&self) -> impl Iterator<Item = Endpoint> { self.services.values().flat_map(Service::endpoints) }

    pub(super) fn targets(&self) -> impl Iterator<Item = (&str, Endpoint, &Health)> {
        self.services
            .iter()
            .flat_map(|(name, service)| service.monitored().into_iter().flat_map(move |(servers, health)| servers.iter().filter_map(move |server| Some((name.as_str(), server.endpoint()?, health)))))
    }

    pub(super) fn health(&self, route: &str, endpoint: &Endpoint) -> Option<&Health> {
        let service = &self.routers.get(route)?.service;
        let children = match self.services.get(service)? {
            Service::LoadBalancer { .. } => Vec::new(),
            Service::Weighted { services, .. } => services.iter().map(|child| child.name.as_str()).collect(),
        };
        self.targets().find(|(name, target, _)| (*name == service || children.contains(name)) && target == endpoint).map(|(.., health)| health)
    }

    // --- [FILES]

    pub(super) fn file_name(file: &str) -> String { format!("{file}.yml") }

    pub(super) fn read(contents: &[u8]) -> Result<Self, RouteError> { Ok(decode::<Document<Self>>(contents)?.http.unwrap_or_default()) }

    pub fn render(&self) -> Result<Vec<u8>, RouteError> {
        let document = Document { http: Some(self).filter(|routes| !routes.is_empty()) };
        Ok(serde_json::to_string(&document)?.replace("{{", r"{\u007b").into_bytes())
    }

    pub(super) fn marker(&self) -> Result<Option<Service>, RouteError> {
        let mark = |contents: Vec<u8>| Service::LoadBalancer { servers: vec![Server { url: hex::encode(Sha256::digest(contents)) }], servers_transport: None, health_check: None };
        (!self.is_empty()).then(|| self.render().map(mark)).transpose()
    }

    pub(super) fn contents(&self, file: &str) -> Result<Option<Vec<u8>>, RouteError> {
        let marked = self.marker()?.map(|marker| {
            let services = self.services.clone().into_iter().chain([(Self::file_name(file), marker)]).collect();
            Self { services, ..self.clone() }
        });
        marked.as_ref().map(Self::render).transpose()
    }

    pub(super) fn without_marker(mut self, file: &str) -> Self {
        drop(self.services.remove(&Self::file_name(file)));
        self
    }
}

// --- [ROUTERS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Router {
    pub(super) entry_points: BTreeSet<String>,
    pub(super) rule: String,
    pub(super) priority: usize,
    pub(super) service: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) middlewares: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) tls: Option<Tls>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) responding_timeouts: Option<RespondingTimeouts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RespondingTimeouts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) read_timeout: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cert_resolver: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(super) enum Middleware {
    Headers { custom_request_headers: BTreeMap<String, String> },
}

// --- [SERVICES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(super) enum Service {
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
    pub(super) fn endpoints(&self) -> impl Iterator<Item = Endpoint> {
        let servers = match self {
            Self::LoadBalancer { servers, .. } => servers.as_slice(),
            Self::Weighted { .. } => &[],
        };
        servers.iter().filter_map(Server::endpoint)
    }

    fn monitored(&self) -> Option<(&[Server], &Health)> {
        match self {
            Self::LoadBalancer { servers, health_check, .. } => health_check.as_ref().map(|health| (servers.as_slice(), health)),
            Self::Weighted { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WeightedServer {
    pub(super) name: String,
    pub(super) weight: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[expect(clippy::empty_structs_with_brackets, reason = "Traefik enables health propagation with an empty JSON object")]
pub(super) struct WeightedHealth {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Server {
    pub(super) url: String,
}

impl Server {
    fn endpoint(&self) -> Option<Endpoint> {
        let url = Url::parse(&self.url).ok()?;
        let port = NonZero::new(url.port_or_known_default()?)?;
        let socket = |ip: IpAddr| Endpoint::Socket((ip, port.get()).into());
        Some(match url.host()? {
            Host::Ipv4(address) => socket(address.into()),
            Host::Ipv6(address) => socket(address.into()),
            Host::Domain(host) => host.parse::<IpAddr>().map_or_else(|_| Endpoint::Name { host: host.to_owned(), port }, socket),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Health {
    pub(super) path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(serialize_with = "Health::duration", deserialize_with = "unsigned_duration::required::deserialize")]
    interval: Duration,
    #[serde(serialize_with = "Health::duration", deserialize_with = "unsigned_duration::required::deserialize")]
    timeout: Duration,
    follow_redirects: bool,
}

impl Health {
    pub(super) fn new(Probe { path, interval, timeout, expected }: Probe, hostname: Option<String>) -> Self {
        let status = match expected {
            Expected::Success | Expected::Answer => None,
            Expected::Status(status) => Some(status.as_u16()),
        };
        Self { path, hostname, status, interval, timeout, follow_redirects: false }
    }

    pub(super) fn expected(&self) -> Expected { self.status.and_then(|status| StatusCode::from_u16(status).ok()).map_or(Expected::Success, Expected::Status) }

    pub(super) fn request(&self, endpoint: Endpoint) -> HealthRequest { HealthRequest { endpoint, hostname: self.hostname.clone(), path: self.path.clone(), timeout: self.timeout } }

    fn duration<S: Serializer>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(&format_args!("{}ns", value.as_nanos())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Transport {
    pub(super) max_idle_conns_per_host: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) forwarding_timeouts: Option<ForwardingTimeouts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ForwardingTimeouts {
    #[serde(rename = "responseHeaderTimeout", skip_serializing_if = "Option::is_none")]
    pub(super) response_header: Option<String>,
    #[serde(rename = "idleConnTimeout", skip_serializing_if = "Option::is_none")]
    pub(super) idle_connection: Option<String>,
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

pub(super) fn method_rule(methods: &[Method]) -> String { format!("({})", methods.iter().format_with(" || ", |method, write| write(&format_args!("Method({})", literal(method.as_str().as_bytes()))))) }

pub(super) fn normalize_path(path: &str) -> Vec<u8> {
    let mut components = path.split('%');
    let first = components.next().unwrap_or_default();
    let decoded = components.flat_map(|part| match part.split_at_checked(2).and_then(|(digits, rest)| Some((<[u8; 1]>::from_hex(digits).ok()?, rest))) {
        Some(([byte], rest)) if b":/?#[]@!$&'()*+,;=%".contains(&byte) => format!("%{byte:02X}{rest}").into_bytes(),
        Some((byte, rest)) => [byte.as_slice(), rest.as_bytes()].concat(),
        None => format!("%25{part}").into_bytes(),
    });
    first.bytes().chain(decoded).collect()
}

pub(super) fn path_rule(prefix: &[u8]) -> String {
    match prefix {
        [.., b'/'] => format!("PathPrefix({})", literal(prefix)),
        exact => format!("(Path({}) || PathPrefix({}))", literal(exact), literal(&[exact, b"/"].concat())),
    }
}

// --- [DECODING]

pub(super) fn decode<T: DeserializeOwned>(answer: &[u8]) -> Result<T, RouteError> {
    let mut json = serde_json::Deserializer::from_slice(answer);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}
