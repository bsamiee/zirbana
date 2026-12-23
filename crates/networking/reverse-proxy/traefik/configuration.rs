use core::net::{IpAddr, SocketAddr};
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::errors::RouteError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Document<Http> {
    #[serde(skip_serializing_if = "Option::is_none")]
    http: Option<Http>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Http {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routers: BTreeMap<String, Router>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub middlewares: BTreeMap<String, Middleware>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, Service>,
    #[serde(default, rename = "serversTransports", skip_serializing_if = "BTreeMap::is_empty")]
    pub transports: BTreeMap<String, Transport>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Router {
    #[serde(default)]
    pub entry_points: BTreeSet<String>,
    #[serde(default)]
    pub rule: String,
    #[serde(default)]
    pub priority: usize,
    #[serde(default)]
    pub service: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub middlewares: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<Tls>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tls {
    #[serde(default)]
    pub cert_resolver: String,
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
    pub max_idle_conns_per_host: isize,
    pub forwarding_timeouts: Timeouts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Timeouts {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_header_timeout: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENCODING]

impl Http {
    pub fn read(file: &[u8]) -> Result<Self, RouteError> { Ok(toml::from_str::<Document<Self>>(core::str::from_utf8(file)?)?.http.unwrap_or_default()) }

    pub fn render(&self) -> Result<Vec<u8>, RouteError> { Ok(toml::to_string(&Document { http: (*self != Self::default()).then_some(self) })?.into_bytes()) }
}

pub fn literal(value: &str) -> Result<String, RouteError> { Ok(serde_json::to_string(value)?.replace('{', r"\u007b").replace('}', r"\u007d")) }

pub fn segment_rule(path: &str) -> Result<String, RouteError> { Ok(format!("Path({}) || PathPrefix({})", literal(path)?, literal(&format!("{path}/"))?)) }

// --- [UPSTREAMS]

impl LoadBalancer {
    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.servers.iter().filter_map(|server| server.endpoint().map(|(_, socket)| socket)) }
}

impl Server {
    pub(super) fn endpoint(&self) -> Option<(Url, SocketAddr)> {
        let url = Url::parse(&self.url).ok()?;
        let address = match url.host()? {
            Host::Ipv4(host) => Some(IpAddr::V4(host)),
            Host::Ipv6(host) => Some(IpAddr::V6(host)),
            Host::Domain(_) => None,
        }?;
        let port = url.port_or_known_default()?;
        Some((url, SocketAddr::new(address, port)))
    }

    pub(super) fn replace_address(&mut self, addresses: &BTreeMap<SocketAddr, SocketAddr>) -> Result<(), RouteError> {
        let unnamed = || RouteError::Upstream(self.url.clone());
        let (mut url, prior) = self.endpoint().ok_or_else(unnamed)?;
        let current = addresses.get(&prior).ok_or(RouteError::UnknownUpstream(prior))?;
        url.set_ip_host(current.ip()).and_then(|()| url.set_port(Some(current.port()))).map_err(|()| unnamed())?;
        self.url = match (url.scheme(), url.path(), url.query(), url.fragment()) {
            ("http", "/", None, None) if url.username().is_empty() && url.password().is_none() => format!("http://{current}"),
            _ => url.into(),
        };
        Ok(())
    }
}
