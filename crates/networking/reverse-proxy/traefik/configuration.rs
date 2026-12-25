use core::net::SocketAddr;
use std::collections::{BTreeMap, BTreeSet};

use hex::FromHex;
use jiff::SignedDuration;
use serde::de::Error;
use serde::{Deserialize, Serialize};
use url::{Position, Url};

use crate::routes::RouteError;

// --- [VALUES] --------------------------------------------------------------------------

const BRACES: &str = "{{";

const TEMPLATED_BRACES: &str = r#"{{"{{"}}"#;

const RESERVED: &[u8] = b":/?#[]@!$&'()*+,;=%";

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
    pub read_timeout: Option<Timeout>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cert_resolver: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Middleware {
    pub headers: Headers,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Headers {
    pub custom_request_headers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub load_balancer: LoadBalancer,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadBalancer {
    #[serde(default)]
    pub servers: Vec<Server>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub servers_transport: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    pub url: String,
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
    pub response_header: Option<Timeout>,
    #[serde(rename = "idleConnTimeout", skip_serializing_if = "Option::is_none")]
    pub idle_connection: Option<Timeout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct Timeout(pub SignedDuration);

impl From<Timeout> for String {
    fn from(Timeout(limit): Timeout) -> Self { format!("{}ns", limit.as_nanos()) }
}

impl TryFrom<String> for Timeout {
    type Error = jiff::Error;

    fn try_from(limit: String) -> Result<Self, Self::Error> { limit.parse().map(Self) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

impl Routes {
    pub fn read(file: &[u8]) -> Result<Self, RouteError> {
        let document = str::from_utf8(file).map_err(toml::de::Error::custom)?.replace(TEMPLATED_BRACES, BRACES);
        Ok(toml::from_str::<Document<Self>>(&document)?.http.unwrap_or_default())
    }

    pub fn render(&self) -> Result<Vec<u8>, RouteError> {
        let document = toml::to_string(&Document { http: Some(self).filter(|routes| **routes != Self::default()) })?;
        Ok(document.replace(BRACES, TEMPLATED_BRACES).into_bytes())
    }
}

// --- [RULES]

fn literal(value: &[u8]) -> String { format!("\"{}\"", value.escape_ascii()).replace(r"\'", "'") }

pub(super) fn host_name(host: &str) -> String {
    match url::Host::parse(host) {
        Ok(url::Host::Ipv6(address)) => address.to_string(),
        Ok(host) => host.to_string(),
        Err(_) => host.to_owned(),
    }
}

pub(super) fn host_rule(host: &str) -> String { format!("Host({})", literal(host_name(host).as_bytes())) }

pub(super) fn routing_path(path: &str) -> Vec<u8> {
    let (first, escaped) = path.split_once('%').map_or((path, None), |(first, escaped)| (first, Some(escaped)));
    let decoded = escaped.into_iter().flat_map(|escaped| escaped.split('%')).flat_map(|part| {
        match part.split_at_checked(2).and_then(|(digits, rest)| Some((<[u8; 1]>::from_hex(digits).ok()?, rest))) {
            Some(([byte], rest)) if RESERVED.contains(&byte) => format!("%{byte:02X}{rest}").into_bytes(),
            Some((byte, rest)) => [byte.as_slice(), rest.as_bytes()].concat(),
            None => format!("%25{part}").into_bytes(),
        }
    });
    first.bytes().chain(decoded).collect()
}

#[must_use]
pub fn segment_rule(path: &str) -> String {
    let path = routing_path(path);
    match path.as_slice() {
        [.., b'/'] => format!("PathPrefix({})", literal(&path)),
        exact => format!("Path({}) || PathPrefix({})", literal(exact), literal(&[exact, b"/"].concat())),
    }
}

// --- [UPSTREAMS]

impl LoadBalancer {
    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.servers.iter().filter_map(|server| server.endpoint().map(|(_, socket)| socket)) }
}

impl Server {
    fn endpoint(&self) -> Option<(Url, SocketAddr)> {
        let url = Url::parse(&self.url).ok()?;
        let socket = format!("{}:{}", url.host()?, url.port_or_known_default()?).parse().ok()?;
        Some((url, socket))
    }

    pub(super) fn replace_address(&mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<(), RouteError> {
        let moved = self.endpoint().and_then(|(url, prior)| {
            let target = Some(&url[Position::AfterPort..]).filter(|target| *target != "/").unwrap_or_default();
            Some(format!("{}{}{target}", &url[..Position::BeforeHost], addresses.get(&prior)?))
        });
        self.url = moved.ok_or_else(|| RouteError::Upstream(self.url.clone()))?;
        Ok(())
    }
}
