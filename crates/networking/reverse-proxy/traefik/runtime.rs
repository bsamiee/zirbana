use core::net::SocketAddr;
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use super::RouteError;
use super::configuration::{Middleware, Router, Routes, Server, Service, host_rule, normalize_hostname};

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
    configuration: Option<T>,
    #[serde(default, rename = "error")]
    errors: Vec<String>,
}

pub(super) enum ConfigurationIssue {
    Rejected(String),
    Pending(String),
}

impl LoadedConfiguration {
    #[must_use]
    pub fn routes_host(&self, entry_point: &str, host: &str) -> bool {
        let rule = host_rule(&normalize_hostname(host));
        let active = self.routers.values().filter(|router| router.errors.is_empty()).filter_map(|router| router.configuration.as_ref());
        active.filter(|router| !router.service.ends_with("@internal")).any(|router| router.entry_points.contains(entry_point) && router.rule.starts_with(&rule))
    }

    #[must_use]
    pub fn serves(&self, file: &str, routes: &Routes) -> bool { self.issues(file, routes).is_some_and(|issues| issues.is_empty()) }

    pub(super) fn issues(&self, file: &str, routes: &Routes) -> Option<Vec<ConfigurationIssue>> {
        let loaded = self.services.get(&configuration_file(file)).and_then(|mark| mark.configuration.as_ref());
        (loaded == revision_service(routes).ok()?.as_ref()).then(|| {
            let middlewares = issues("middleware", &self.middlewares, &routes.middlewares, Middleware::eq);
            let services = issues("service", &self.services, &routes.services, Service::is_loaded_as);
            issues("router", &self.routers, &routes.routers, Router::is_loaded_as).chain(middlewares).chain(services).collect()
        })
    }

    pub(super) fn upstreams_of(&self, routers: impl IntoIterator<Item: AsRef<str>>) -> impl Iterator<Item = SocketAddr> {
        let services = routers.into_iter().filter_map(move |id| self.services.get(without_file_provider(&self.routers.get(id.as_ref())?.configuration.as_ref()?.service))?.configuration.as_ref());
        services.flat_map(Service::upstreams)
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().filter_map(|service| service.configuration.as_ref()).flat_map(Service::upstreams) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn from_files<'wire, D, T>(deserializer: D) -> Result<BTreeMap<String, Loaded<T>>, D::Error>
where
    D: Deserializer<'wire>,
    T: Deserialize<'wire>,
{
    Ok(BTreeMap::<String, Loaded<T>>::deserialize(deserializer)?.into_iter().filter_map(|(id, loaded)| Some((id.strip_suffix("@file")?.to_owned(), loaded))).collect())
}

pub(super) fn without_file_provider(name: &str) -> &str { name.strip_suffix("@file").unwrap_or(name) }

// --- [REVISIONS]

pub(super) fn configuration_file(file: &str) -> String { format!("{file}.yml") }

fn revision_service(routes: &Routes) -> Result<Option<Service>, RouteError> {
    let mark = |file: Vec<u8>| Service::LoadBalancer { servers: vec![Server { url: hex::encode(Sha256::digest(file)) }], servers_transport: None };
    (*routes != Routes::default()).then(|| routes.render().map(mark)).transpose()
}

pub(super) fn render_revision(file: &str, routes: &Routes) -> Result<Option<Vec<u8>>, RouteError> {
    revision_service(routes)?
        .map(|revision| {
            let mut configuration = routes.clone();
            drop(configuration.services.insert(configuration_file(file), revision));
            configuration.render()
        })
        .transpose()
}

// --- [COMPARISON]

fn issues<T>(kind: &str, loaded: &BTreeMap<String, Loaded<T>>, expected: &BTreeMap<String, T>, is_loaded_as: fn(&T, &T) -> bool) -> impl Iterator<Item = ConfigurationIssue> {
    expected.iter().filter_map(move |(id, wanted)| match loaded.get(id) {
        Some(Loaded { errors, .. }) if !errors.is_empty() => Some(ConfigurationIssue::Rejected(format!("{kind} {id}: {}", errors.join(", ")))),
        Some(Loaded { configuration: Some(active), .. }) if is_loaded_as(wanted, active) => None,
        Some(_) => Some(ConfigurationIssue::Pending(format!("{kind} {id} loaded with a different configuration"))),
        None => Some(ConfigurationIssue::Pending(format!("{kind} {id} is absent"))),
    })
}

impl Router {
    fn is_loaded_as(&self, held: &Self) -> bool {
        (self.entry_points.is_empty() || self.entry_points == held.entry_points)
            && (self.priority == 0 || self.priority == held.priority)
            && (self.tls.is_none() || self.tls == held.tls)
            && (&self.rule, without_file_provider(&self.service)) == (&held.rule, without_file_provider(&held.service))
            && held.middlewares.len() >= self.middlewares.len()
            && held.middlewares.iter().rev().zip(self.middlewares.iter().rev()).all(|(active, expected)| without_file_provider(active) == without_file_provider(expected))
    }
}

impl Service {
    fn is_loaded_as(&self, held: &Self) -> bool {
        let [wanted, serving] = [self, held].map(|Self::LoadBalancer { servers, servers_transport }| (servers, servers_transport.as_deref().map(without_file_provider)));
        wanted == serving
    }
}
