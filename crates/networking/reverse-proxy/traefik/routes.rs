use core::net::{AddrParseError, SocketAddr};
use core::str::FromStr;
use core::{fmt, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use http::{Method, StatusCode};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use sha2::{Digest, Sha256};

use super::RouteError;
use super::configuration::{normalize_hostname, normalize_path};
use super::health::{Expected, HealthRequest, Probe};
use super::startup::{EntryPoint, Tls};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [BACKENDS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, derive_more::From)]
#[serde(untagged)]
pub enum Endpoint {
    #[from]
    Socket(SocketAddr),
    #[display("{host}:{port}")]
    Name { host: String, port: NonZero<u16> },
}

impl FromStr for Endpoint {
    type Err = AddrParseError;

    fn from_str(authority: &str) -> Result<Self, AddrParseError> {
        let named = || authority.rsplit_once(':').and_then(|(host, port)| Some(Self::Name { host: host.to_owned(), port: port.parse().ok()? }));
        authority.parse().map(Self::Socket).or_else(|unparsed| named().ok_or(unparsed))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[display("http")]
    Http1,
    #[display("h2c")]
    Http2,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Backend {
    pub endpoint: Endpoint,
    pub protocol: Protocol = Protocol::Http1,
    pub probe: Option<Probe> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub weight: NonZero<u32> = NonZero::<u32>::MIN,
    pub backends: BTreeSet<Backend>,
}

// --- [ROUTES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Listener {
    pub name: String,
    pub tls: Tls,
    pub requires_proxy: bool,
    pub removed_headers: BTreeSet<String>,
}

impl From<EntryPoint<'_>> for Listener {
    fn from(entry: EntryPoint<'_>) -> Self {
        Self { name: entry.name.to_owned(), tls: entry.tls, requires_proxy: entry.requires_proxy, removed_headers: entry.dropped_headers().map(str::to_owned).collect() }
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Http {
    pub host: Option<String> = None,
    pub path: Option<String> = None,
    #[serde_as(as = "Vec<DisplayFromStr>")]
    pub methods: Vec<Method> = Vec::new(),
    pub request_headers: BTreeMap<String, Option<String>> = BTreeMap::new(),
    pub response_timeout: Option<Duration> = None,
}

impl Http {
    pub(super) fn prefix(&self) -> &str { self.path.as_deref().unwrap_or("/") }

    fn hostname(&self) -> Option<&str> { self.host.as_deref().filter(|host| !host.starts_with('*')) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Route {
    pub entry_point: Listener,
    pub http: Option<Http>,
    pub revisions: BTreeMap<String, Revision>,
}

impl fmt::Display for Route {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.http {
            Some(http) => write!(out, "{}{} on {}", http.host.as_deref().unwrap_or("any host "), http.prefix(), self.entry_point.name),
            None => write!(out, "every connection on {}", self.entry_point.name),
        }
    }
}

impl Route {
    pub fn name(&self) -> String {
        let Some(http) = &self.http else { return self.entry_point.name.clone() };
        let methods = http.methods.iter().flat_map(|method| [" ", method.as_str()]).collect::<String>();
        let requests = Sha256::digest([normalize_path(http.prefix()), methods.into_bytes()].concat());
        format!("{}_{}_{}", self.entry_point.name, http.host.as_deref().map_or_default(normalize_hostname), hex::encode(requests))
    }

    fn refusal(&self) -> Option<RouteError> {
        let revision = self.revisions.keys().find(|revision| revision.contains('@')).map(|revision| RouteError::Revision { revision: revision.clone() });
        let http = self.http.as_ref().filter(|http| !http.prefix().starts_with('/') || http.prefix().contains(['?', '#']));
        revision.or_else(|| http.map(|http| RouteError::Path { host: http.host.as_deref().unwrap_or("any host").to_owned(), path: http.prefix().to_owned() }))
    }

    // --- [BACKENDS]

    pub(super) fn backends(&self) -> impl Iterator<Item = &Backend> { self.revisions.values().flat_map(|revision| &revision.backends) }

    pub(super) fn request(&self, backend: &Backend) -> Option<HealthRequest> {
        let hostname = self.http.as_ref().and_then(Http::hostname).map(str::to_owned);
        Some(HealthRequest { hostname, endpoint: backend.endpoint.clone(), protocol: backend.protocol, probe: backend.probe.clone()? })
    }

    pub(super) fn requests(&self) -> impl Iterator<Item = HealthRequest> { self.backends().filter_map(|backend| self.request(backend)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Learned {
    pub(super) is_silent: bool,
    pub(super) expected: Expected,
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routes {
    declared: BTreeMap<String, Route>,
    #[serde_as(as = "Vec<(_, _)>")]
    learned: BTreeMap<HealthRequest, Learned>,
}

impl Routes {
    pub fn new(routes: impl IntoIterator<Item = Route>) -> Result<Self, RouteError> {
        routes.into_iter().try_fold(Self::default(), |mut named, route| {
            route.refusal().map_or(Ok(()), Err)?;
            named.declared.try_insert(route.name(), route).map_err(|taken| RouteError::Duplicate { route: taken.value.to_string() })?;
            Ok(named)
        })
    }

    pub const fn is_empty(&self) -> bool { self.declared.is_empty() }

    pub(super) fn get(&self, name: &str) -> Option<&Route> { self.declared.get(name) }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &Route)> { self.declared.iter().map(|(name, route)| (name.as_str(), route)) }

    pub(super) fn names_beside(&self, other: &Self) -> impl Iterator<Item = &str> { self.declared.keys().filter(move |name| !other.declared.contains_key(*name)).map(String::as_str) }

    pub(super) fn declares(&self, former: &Self) -> bool { self.declared == former.declared }

    // --- [BACKENDS]

    pub fn with_backends_of(&self, other: &Self) -> Self {
        let led = |name: &str| other.get(name).map_or_default(|route| route.revisions.clone());
        Self { declared: self.declared.iter().map(|(name, route)| (name.clone(), Route { revisions: led(name), ..route.clone() })).collect(), learned: other.learned.clone() }
    }

    pub(super) fn requests(&self) -> impl Iterator<Item = HealthRequest> { self.declared.values().flat_map(Route::requests) }

    pub(super) fn learned(&self, request: &HealthRequest) -> Learned { self.learned.get(request).copied().unwrap_or(Learned { is_silent: false, expected: request.probe.expected() }) }

    pub(super) fn accepts(&self, request: &HealthRequest, answer: &Result<StatusCode, String>) -> bool { answer.as_ref().is_ok_and(|status| self.learned(request).expected.accepts(*status)) }

    pub(super) fn settled(&self, former: &Self, answers: &BTreeMap<HealthRequest, Result<StatusCode, String>>) -> Self {
        let served = former.requests().collect::<BTreeSet<_>>();
        let learned = self.requests().filter_map(|request| {
            let answered = answers.get(&request).and_then(|answer| request.probe.expected().held(*answer.as_ref().ok()?));
            let answered = answered.map(|expected| Learned { is_silent: false, expected });
            let learned = answered.or_else(|| served.contains(&request).then(|| Learned { is_silent: true, ..former.learned(&request) }))?;
            Some((request, learned))
        });
        Self { declared: self.declared.clone(), learned: learned.collect() }
    }

    pub(super) fn refused(&self) -> impl Iterator<Item = HealthRequest> { self.requests().filter(|request| !self.learned.contains_key(request)) }

    pub(super) fn deserting(&self, former: &Self) -> impl Iterator<Item = (Vec<HealthRequest>, Vec<Option<HealthRequest>>)> {
        self.declared.iter().filter_map(move |(name, route)| {
            let silent = route.backends().map(|backend| route.request(backend).filter(|request| self.learned(request).is_silent)).collect::<Option<Vec<_>>>().filter(|silent| !silent.is_empty())?;
            let is_leaving = |backend: &&Backend| route.backends().all(|own| (&own.endpoint, own.protocol) != (&backend.endpoint, backend.protocol));
            let leaving = former.get(name).map_or_else(|| vec![None], |former| former.backends().filter(is_leaving).map(|backend| former.request(backend)).collect());
            Some((silent, leaving))
        })
    }

    // --- [ENTRY_POINTS]

    pub fn reachable(&self, next: &Self, open: &BTreeSet<String>, interchangeable: &[EntryPoint<'_>]) -> Self {
        let answers_at = |route: &Route, entry: &EntryPoint<'_>| route.http.is_some() && route.entry_point.name == entry.name;
        let visited = interchangeable.iter().filter(|entry| open.contains(entry.name) && next.declared.values().any(|route| answers_at(route, entry)));
        let shared = self.declared.values().filter(|route| interchangeable.iter().any(|entry| answers_at(route, entry)));
        let moved = shared.cartesian_product(visited).map(|(route, entry)| Route { entry_point: (*entry).into(), ..route.clone() });
        let own = self.declared.iter().filter(|(_, route)| open.contains(&route.entry_point.name)).map(|(name, route)| (name.clone(), route.clone()));
        Self { declared: moved.map(|route| (route.name(), route)).chain(own).collect(), learned: self.learned.clone() }
    }
}
