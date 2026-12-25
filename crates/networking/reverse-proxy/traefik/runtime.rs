use core::iter;
use core::net::SocketAddr;
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use super::RouteError;
use super::configuration::{Middleware, Router, Routes, Server, Service, host_rule};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct LoadedConfiguration {
    #[serde(default, deserialize_with = "from_files")]
    routers: BTreeMap<String, Loaded<Router>>,
    #[serde(default, deserialize_with = "from_files")]
    middlewares: BTreeMap<String, Loaded<Middleware>>,
    #[serde(default, deserialize_with = "from_files")]
    services: BTreeMap<String, Loaded<Service>>,
}

#[derive(Debug, Deserialize)]
struct Loaded<T> {
    #[serde(flatten)]
    stated: Option<T>,
    #[serde(default)]
    error: Vec<String>,
}

pub(super) struct Fault {
    pub is_refused: bool,
    pub reason: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn from_files<'wire, D, T>(held: D) -> Result<BTreeMap<String, Loaded<T>>, D::Error>
where
    D: Deserializer<'wire>,
    T: Deserialize<'wire>,
{
    let held = BTreeMap::<String, Loaded<T>>::deserialize(held)?;
    Ok(held.into_iter().filter_map(|(id, loaded)| Some((id.strip_suffix("@file")?.to_owned(), loaded))).collect())
}

pub(super) fn local(name: &str) -> &str { name.strip_suffix("@file").unwrap_or(name) }

// --- [REVISIONS]

pub(super) fn document(file: &str) -> String { format!("{file}.yml") }

fn revision(routes: &Routes) -> Result<Option<Service>, RouteError> {
    let mark = |file: Vec<u8>| Service::LoadBalancer { servers: vec![Server { url: hex::encode(Sha256::digest(file)) }], servers_transport: None };
    (*routes != Routes::default()).then(|| routes.render().map(mark)).transpose()
}

pub(super) fn marked(file: &str, routes: &Routes) -> Result<Option<Vec<u8>>, RouteError> {
    let Some(mark) = revision(routes)? else { return Ok(None) };
    let services = iter::chain(routes.services.clone(), [(document(file), mark)]).collect();
    Routes { services, ..routes.clone() }.render().map(Some)
}

// --- [ROUTES]

impl LoadedConfiguration {
    #[must_use]
    pub fn routes_host(&self, entry_point: &str, host: &str) -> bool {
        let rule = host_rule(host);
        let active = self.routers.values().filter(|router| router.error.is_empty()).filter_map(|router| router.stated.as_ref());
        active.filter(|router| !router.service.ends_with("@internal")).any(|router| router.entry_points.contains(entry_point) && router.rule.starts_with(&rule))
    }

    #[must_use]
    pub fn serves(&self, file: &str, routes: &Routes) -> bool { self.faults(file, routes).is_some_and(|faults| faults.is_empty()) }

    pub(super) fn faults(&self, file: &str, routes: &Routes) -> Option<Vec<Fault>> {
        let loaded = self.services.get(&document(file)).and_then(|mark| mark.stated.as_ref());
        (loaded == revision(routes).ok()?.as_ref()).then(|| {
            let middlewares = faults("middleware", &self.middlewares, &routes.middlewares, Middleware::eq);
            let services = faults("service", &self.services, &routes.services, Service::is_loaded_as);
            faults("router", &self.routers, &routes.routers, Router::is_loaded_as).chain(middlewares).chain(services).collect()
        })
    }

    // --- [UPSTREAMS]

    pub(super) fn upstreams_of(&self, routers: impl IntoIterator<Item: AsRef<str>>) -> impl Iterator<Item = SocketAddr> {
        let services = routers.into_iter().filter_map(move |id| self.services.get(local(&self.routers.get(id.as_ref())?.stated.as_ref()?.service))?.stated.as_ref());
        services.flat_map(Service::upstreams)
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().filter_map(|service| service.stated.as_ref()).flat_map(Service::upstreams) }
}

fn faults<T>(kind: &str, loaded: &BTreeMap<String, Loaded<T>>, stated: &BTreeMap<String, T>, is_loaded_as: fn(&T, &T) -> bool) -> impl Iterator<Item = Fault> {
    stated.iter().filter_map(move |(id, wanted)| {
        let (is_refused, reason) = match loaded.get(id) {
            Some(Loaded { error, .. }) if !error.is_empty() => (true, format!("{kind} {id}: {}", error.join(", "))),
            Some(Loaded { stated: Some(held), .. }) if is_loaded_as(wanted, held) => return None,
            Some(_) => (false, format!("another file states {kind} {id} in another way, and that one counts")),
            None => (false, format!("{kind} {id} is absent")),
        };
        Some(Fault { is_refused, reason })
    })
}

impl Router {
    fn is_loaded_as(&self, held: &Self) -> bool {
        let [wanted, chain] = [self, held].map(|router| router.middlewares.iter().map(|name| local(name)).collect::<Vec<_>>());
        (self.entry_points.is_empty() || self.entry_points == held.entry_points)
            && (self.priority == 0 || self.priority == held.priority)
            && (self.tls.is_none() || self.tls == held.tls)
            && (&self.rule, local(&self.service)) == (&held.rule, local(&held.service))
            && chain.ends_with(&wanted)
    }
}

impl Service {
    fn is_loaded_as(&self, held: &Self) -> bool {
        let [wanted, serving] = [self, held].map(|Self::LoadBalancer { servers, servers_transport }| (servers, servers_transport.as_deref().map(local)));
        wanted == serving
    }
}
