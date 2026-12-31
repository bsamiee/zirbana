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
use super::health::{HealthRequest, Probe};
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
    pub is_silent: bool = false,
}

impl Backend {
    fn is_known_as(&self, known: &Self) -> bool {
        let probe = self.probe.as_ref().map(|probe| known.probe.as_ref().map_or_else(|| probe.clone(), |known| probe.expecting(known.expected())));
        *known == Self { probe, is_silent: known.is_silent, ..self.clone() }
    }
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

    pub(super) fn hostname(&self) -> Option<&str> { self.host.as_deref().filter(|host| !host.starts_with('*')) }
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

    pub(super) fn judge<'answers>(&self, backend: &Backend, answers: &'answers BTreeMap<HealthRequest, Result<StatusCode, String>>) -> Result<Backend, &'answers HealthRequest> {
        let asked = self.request(backend).and_then(|request| answers.get_key_value(&request));
        let judged = asked.map(|(request, answer)| request.accepted(answer).map(|status| request.probe.expecting(status.into())).ok_or(request));
        Ok(Backend { probe: judged.transpose()?.or_else(|| backend.probe.clone()), is_silent: false, ..backend.clone() })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Routes(BTreeMap<String, Route>);

impl Routes {
    pub fn new(routes: impl IntoIterator<Item = Route>) -> Result<Self, RouteError> {
        routes.into_iter().try_fold(Self::default(), |mut named, route| {
            route.refusal().map_or(Ok(()), Err)?;
            named.0.try_insert(route.name(), route).map_err(|taken| RouteError::Duplicate { route: taken.value.to_string() })?;
            Ok(named)
        })
    }

    pub const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(super) fn get(&self, name: &str) -> Option<&Route> { self.0.get(name) }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &Route)> { self.0.iter().map(|(name, route)| (name.as_str(), route)) }

    pub(super) fn names_beside(&self, other: &Self) -> impl Iterator<Item = &str> { self.0.keys().filter(move |name| !other.0.contains_key(*name)).map(String::as_str) }

    // --- [BACKENDS]

    pub fn with_backends_of(&self, other: &Self) -> Self {
        let led = |name: &str| other.0.get(name).map_or_default(|route| route.revisions.clone());
        Self(self.0.iter().map(|(name, route)| (name.clone(), Route { revisions: led(name), ..route.clone() })).collect())
    }

    pub(super) fn requests(&self) -> impl Iterator<Item = HealthRequest> { self.0.values().flat_map(|route| route.backends().filter_map(move |backend| route.request(backend))) }

    fn revise<Refused: Clone>(&self, former: &Self, revise: impl Fn(&Route, &Backend, Option<&Backend>) -> Result<Backend, Refused>) -> (Self, Vec<Refused>) {
        let revised = self.0.iter().map(|(name, route)| {
            let revisions = route.revisions.iter().map(|(label, revision)| {
                let known = former.0.get(name).and_then(|former| former.revisions.get(label));
                let recall = |backend: &Backend| known.into_iter().flat_map(|known| &known.backends).find(|known| backend.is_known_as(known));
                let (backends, refused): (BTreeSet<_>, Vec<_>) = revision.backends.iter().map(|backend| revise(route, backend, recall(backend))).partition_result();
                ((label.clone(), Revision { backends, ..*revision }), refused)
            });
            let (revisions, refused): (BTreeMap<_, _>, Vec<_>) = revisions.unzip();
            ((name.clone(), Route { revisions, ..route.clone() }), refused.concat())
        });
        let (routes, refused): (BTreeMap<_, _>, Vec<_>) = revised.unzip();
        (Self(routes), refused.concat())
    }

    pub(super) fn recalling(&self, former: &Self) -> Self { self.revise(former, |_, backend, known| Ok::<_, !>(known.unwrap_or(backend).clone())).0 }

    pub(super) fn settle<'answers>(&self, former: &Self, answers: &'answers BTreeMap<HealthRequest, Result<StatusCode, String>>) -> (Self, Vec<&'answers HealthRequest>) {
        self.revise(former, |route, backend, known| route.judge(backend, answers).or_else(|refused| known.map(|known| Backend { is_silent: true, ..known.clone() }).ok_or(refused)))
    }

    pub(super) fn silenced<'answers>(
        &self,
        former: &Self,
        answers: &'answers BTreeMap<HealthRequest, Result<StatusCode, String>>,
    ) -> impl Iterator<Item = (Vec<&'answers HealthRequest>, Vec<Option<HealthRequest>>)> {
        self.0.iter().filter_map(move |(name, route)| {
            let silent = route.backends().map(|backend| route.judge(backend, answers).err()).collect::<Option<Vec<_>>>().filter(|silent| !silent.is_empty())?;
            let former = former.0.get(name)?;
            let is_leaving = |backend: &&Backend| route.backends().all(|own| (&own.endpoint, own.protocol) != (&backend.endpoint, backend.protocol));
            Some((silent, former.backends().filter(is_leaving).map(|backend| former.request(backend)).collect()))
        })
    }

    // --- [ENTRY_POINTS]

    pub fn reachable(&self, next: &Self, open: &BTreeSet<String>, interchangeable: &[EntryPoint<'_>]) -> Self {
        let answers_at = |route: &Route, entry: &EntryPoint<'_>| route.http.is_some() && route.entry_point.name == entry.name;
        let visited = interchangeable.iter().filter(|entry| open.contains(entry.name) && next.0.values().any(|route| answers_at(route, entry)));
        let shared = self.0.values().filter(|route| interchangeable.iter().any(|entry| answers_at(route, entry)));
        let moved = shared.cartesian_product(visited).map(|(route, entry)| Route { entry_point: (*entry).into(), ..route.clone() });
        let own = self.0.iter().filter(|(_, route)| open.contains(&route.entry_point.name)).map(|(name, route)| (name.clone(), route.clone()));
        Self(moved.map(|route| (route.name(), route)).chain(own).collect())
    }
}
