use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use hex::FromHex;
use http::Method;
use itertools::Itertools;
use jiff::fmt::serde::unsigned_duration;
use serde::{Deserialize, Serialize, Serializer, de::DeserializeOwned};
use serde_path_to_error::Track;
use sha2::{Digest, Sha256};
use url::Host;

use super::RouteError;
use super::routes::{Endpoint, attribution};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routes {
    #[serde(skip_serializing_if = "Section::is_empty")]
    pub(super) http: Section,
    #[serde(skip_serializing_if = "Section::is_empty")]
    pub(super) tcp: Section,
}

impl Routes {
    #[must_use]
    pub fn is_empty(&self) -> bool { *self == Self::default() }

    #[must_use]
    pub fn with_backends_of(self, other: &Self) -> Self { Self { http: self.http.with_backends_of(&other.http), tcp: self.tcp.with_backends_of(&other.tcp) } }

    pub(super) fn routers(&self) -> BTreeSet<&str> { iter::chain(self.http.routers.keys(), self.tcp.routers.keys()).map(String::as_str).collect() }

    // --- [FILES]

    pub(super) fn file_name(file: &str) -> String { format!("{file}.yml") }

    pub(super) fn read(contents: &[u8]) -> Result<Self, RouteError> { decode(contents) }

    pub fn render(&self, file: &str) -> Result<Vec<u8>, RouteError> {
        let marked = Section { services: BTreeMap::from([(Self::file_name(file), self.marker()?)]), ..Section::default() };
        Ok(render(&Self { http: self.http.clone().joined(marked), tcp: self.tcp.clone() })?.into_bytes())
    }

    pub(super) fn contents(&self, file: &str) -> Result<Option<Vec<u8>>, RouteError> { (!self.is_empty()).then(|| self.render(file)).transpose() }

    pub(super) fn marker(&self) -> Result<Service, RouteError> { Ok(Service::marker([hex::encode(Sha256::digest(render(self)?))])) }

    pub(super) fn without_marker(mut self, file: &str) -> Self {
        drop(self.http.services.remove(&Self::file_name(file)));
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Section {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) routers: BTreeMap<String, Router>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) middlewares: BTreeMap<String, Middleware>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) services: BTreeMap<String, Service>,
    #[serde(rename = "serversTransports", skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) transports: BTreeMap<String, Transport>,
}

impl Section {
    fn is_empty(&self) -> bool { *self == Self::default() }

    pub(super) fn joined(self, other: Self) -> Self {
        Self {
            routers: self.routers.into_iter().chain(other.routers).collect(),
            middlewares: self.middlewares.into_iter().chain(other.middlewares).collect(),
            services: self.services.into_iter().chain(other.services).collect(),
            transports: self.transports.into_iter().chain(other.transports).collect(),
        }
    }

    pub(super) fn routed(self) -> Self {
        let kept = reached(self.routers.values().map(|router| router.service.as_str()), |name| self.services.get(name)).into_keys().map(str::to_owned).collect::<BTreeSet<_>>();
        let used = self.routers.values().flat_map(|router| &router.middlewares).cloned().collect::<BTreeSet<_>>();
        let services = self.services.into_iter().filter(|(name, _)| kept.contains(name)).collect::<BTreeMap<_, _>>();
        let transported = services.values().filter_map(Service::transport).map(str::to_owned).collect::<BTreeSet<_>>();
        Self {
            middlewares: self.middlewares.into_iter().filter(|(name, _)| used.contains(name)).collect(),
            services,
            transports: self.transports.into_iter().filter(|(name, _)| transported.contains(name)).collect(),
            ..self
        }
    }

    // --- [BACKENDS]

    fn with_backends_of(self, other: &Self) -> Self {
        let retries = other.middlewares.iter().filter(|(_, middleware)| middleware.is_retry()).map(|(name, retry)| (name.clone(), retry.clone())).collect::<BTreeMap<_, _>>();
        let routers = self.routers.into_iter().map(|(name, router)| {
            let retry = Middleware::retry_name(&router.service);
            let own = router.middlewares.into_iter().filter(|middleware| *middleware != retry);
            (name, Router { middlewares: own.chain(retries.contains_key(&retry).then(|| retry.clone())).collect(), ..router })
        });
        let routers = routers.collect();
        let transports = self.transports.into_iter().map(|(name, transport)| (name.clone(), transport.dialing_as(other.transports.get(&name)))).collect();
        let middlewares = self.middlewares.into_iter().filter(|(_, middleware)| !middleware.is_retry()).chain(retries).collect();
        Self { routers, middlewares, services: other.services.clone(), transports }
    }

    pub(super) fn monitored(&self) -> impl Iterator<Item = (&str, &Server, &Health)> {
        let balancers = self.services.iter().filter_map(|(name, service)| Some((name.as_str(), service.servers(), service.health()?)));
        balancers.flat_map(|(name, servers, health)| servers.iter().map(move |server| (name, server, health)))
    }

    pub(super) fn backends(&self, route: &str) -> impl Iterator<Item = (&str, &Server, Option<&Health>)> {
        let own = self.services.iter().filter_map(move |(name, service)| attribution(name).filter(|(owner, _)| *owner == route).map(|(_, revision)| (revision, service)));
        own.flat_map(|(revision, service)| service.servers().iter().map(move |server| (revision, server, service.health())))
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
    Retry { attempts: usize },
}

impl Middleware {
    pub(super) fn retry_name(route: &str) -> String { format!("{route}_retry") }

    const fn is_retry(&self) -> bool { matches!(self, Self::Retry { .. }) }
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
        #[serde(default)]
        services: Vec<WeightedService>,
        #[serde(skip_serializing_if = "Option::is_none")]
        health_check: Option<WeightedHealth>,
    },
}

impl Service {
    pub(super) fn marker(digests: impl IntoIterator<Item = String>) -> Self {
        Self::LoadBalancer { servers: digests.into_iter().map(|url| Server::Http { url }).collect(), servers_transport: None, health_check: None }
    }

    pub(super) fn endpoints(&self) -> impl Iterator<Item = Endpoint> { self.servers().iter().filter_map(Server::endpoint) }

    pub(super) const fn servers(&self) -> &[Server] {
        match self {
            Self::LoadBalancer { servers, .. } => servers.as_slice(),
            Self::Weighted { .. } => &[],
        }
    }

    pub(super) fn transport(&self) -> Option<&str> {
        match self {
            Self::LoadBalancer { servers_transport, .. } => servers_transport.as_deref(),
            Self::Weighted { .. } => None,
        }
    }

    pub(super) const fn health(&self) -> Option<&Health> {
        match self {
            Self::LoadBalancer { health_check, .. } => health_check.as_ref(),
            Self::Weighted { .. } => None,
        }
    }

    fn children(&self) -> impl Iterator<Item = &str> {
        let services = match self {
            Self::Weighted { services, .. } => services.as_slice(),
            Self::LoadBalancer { .. } => &[],
        };
        services.iter().map(|child| without_provider(&child.name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct WeightedService {
    pub(super) name: String,
    pub(super) weight: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[expect(clippy::empty_structs_with_brackets, reason = "Traefik enables health propagation with an empty JSON object")]
pub(super) struct WeightedHealth {}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Server {
    Http { url: String },
    Tcp { address: String },
}

impl Server {
    pub(super) const fn key(&self) -> &str {
        match self {
            Self::Http { url: key } | Self::Tcp { address: key } => key.as_str(),
        }
    }

    pub(super) fn endpoint(&self) -> Option<Endpoint> { Endpoint::parse(self.key().split_once("://").map_or(self.key(), |(_, authority)| authority)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Http,
    Grpc,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Health {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) mode: Option<Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) status: Option<u16>,
    #[serde(serialize_with = "Health::duration", deserialize_with = "unsigned_duration::required::deserialize")]
    pub(super) interval: Duration,
    #[serde(skip_serializing_if = "Option::is_none", serialize_with = "Health::duration", deserialize_with = "unsigned_duration::optional::deserialize")]
    pub(super) unhealthy_interval: Option<Duration>,
    #[serde(serialize_with = "Health::duration", deserialize_with = "unsigned_duration::required::deserialize")]
    pub(super) timeout: Duration,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) follow_redirects: Option<bool>,
}

impl Health {
    pub(super) fn hastened(&self) -> Self { Self { interval: self.interval / 10, unhealthy_interval: Some(self.interval), ..self.clone() } }

    pub(super) fn regular(&self) -> Self { Self { interval: self.unhealthy_interval.unwrap_or(self.interval), unhealthy_interval: None, ..self.clone() } }

    fn duration<S: Serializer>(value: &(impl Copy + Into<Option<Duration>>), serializer: S) -> Result<S::Ok, S::Error> {
        match Into::<Option<Duration>>::into(*value) {
            Some(duration) => serializer.collect_str(&format_args!("{}ns", duration.as_nanos())),
            None => serializer.serialize_none(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub(super) enum Transport {
    Http { max_idle_conns_per_host: i32, forwarding_timeouts: ForwardingTimeouts },
    Tcp { termination_delay: String },
}

impl Transport {
    fn dialing_as(self, other: Option<&Self>) -> Self {
        match (self, other) {
            (Self::Http { max_idle_conns_per_host, forwarding_timeouts }, Some(Self::Http { forwarding_timeouts: ForwardingTimeouts { dial, .. }, .. })) =>
                Self::Http { max_idle_conns_per_host, forwarding_timeouts: ForwardingTimeouts { dial: dial.clone(), ..forwarding_timeouts } },
            (transport @ (Self::Http { .. } | Self::Tcp { .. }), _) => transport,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ForwardingTimeouts {
    #[serde(rename = "dialTimeout", skip_serializing_if = "Option::is_none")]
    pub(super) dial: Option<String>,
    #[serde(rename = "responseHeaderTimeout", skip_serializing_if = "Option::is_none")]
    pub(super) response_header: Option<String>,
    #[serde(rename = "idleConnTimeout")]
    pub(super) idle_connection: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

pub(super) fn without_provider(name: &str) -> &str { name.strip_suffix("@file").unwrap_or(name) }

pub(super) fn reached<'services>(roots: impl IntoIterator<Item = &'services str>, find: impl Fn(&str) -> Option<&'services Service>) -> BTreeMap<&'services str, &'services Service> {
    let found = |name| Some((name, find(name)?));
    let roots = roots.into_iter().map(without_provider).filter_map(found).collect::<BTreeMap<_, _>>();
    let children = roots.values().copied().flat_map(Service::children).filter_map(found).collect::<Vec<_>>();
    roots.into_iter().chain(children).collect()
}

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

// --- [DOCUMENTS]

pub(super) fn render(document: &impl Serialize) -> Result<String, RouteError> { Ok(serde_json::to_string(document)?.replace("{{", r"{\u007b")) }

pub(super) fn decode<T: DeserializeOwned>(answer: &[u8]) -> Result<T, RouteError> {
    let mut json = serde_json::Deserializer::from_slice(answer);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}
