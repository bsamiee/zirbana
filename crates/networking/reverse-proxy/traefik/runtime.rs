use core::net::SocketAddr;
use std::collections::BTreeMap;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::configuration::{LoadBalancer, Middleware, Router, Routes, Server, Service, host_rule};
use super::{FILE_PROVIDER, INTERNAL};
use crate::routes::RouteError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct LoadedConfiguration {
    #[serde(default)]
    routers: BTreeMap<String, Loaded<Router>>,
    #[serde(default)]
    middlewares: BTreeMap<String, Loaded<Middleware>>,
    #[serde(default)]
    services: BTreeMap<String, Loaded<Service>>,
}

#[derive(Debug, Deserialize)]
struct Loaded<T> {
    #[serde(flatten)]
    stated: Option<T>,
    #[serde(default)]
    error: Vec<String>,
}

pub(super) enum Fault {
    Refused(String),
    Displaced(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REVISIONS]

pub(super) fn document(file: &str) -> String { format!("{file}.toml") }

fn revision(routes: &Routes) -> Result<Option<String>, RouteError> { (*routes != Routes::default()).then(|| Ok(hex::encode(Sha256::digest(&routes.render()?)))).transpose() }

pub(super) fn marked(file: &str, routes: &Routes) -> Result<Option<Vec<u8>>, RouteError> {
    let contents = revision(routes)?.map(|url| {
        let mark = Service { load_balancer: LoadBalancer { servers: vec![Server { url }], servers_transport: None } };
        let services = routes.services.clone().into_iter().chain([(document(file), mark)]).collect();
        Routes { services, ..routes.clone() }.render()
    });
    contents.transpose()
}

// --- [ROUTES]

impl LoadedConfiguration {
    #[must_use]
    pub fn routes_host(&self, entry_point: &str, host: &str) -> bool {
        let rule = host_rule(host);
        let active = self.routers.iter().filter(|(id, router)| id.ends_with(FILE_PROVIDER) && router.error.is_empty()).filter_map(|(_, router)| router.stated.as_ref());
        active.filter(|router| !router.service.ends_with(INTERNAL)).any(|router| router.entry_points.contains(entry_point) && router.rule.starts_with(&rule))
    }

    #[must_use]
    pub fn serves(&self, file: &str, routes: &Routes) -> bool { self.faults(file, routes).is_some_and(|faults| faults.is_empty()) }

    pub(super) fn faults(&self, file: &str, routes: &Routes) -> Option<Vec<Fault>> {
        let mark = self.services.get(&provided(&document(file))).and_then(|mark| mark.stated.as_ref()?.load_balancer.servers.first());
        let is_current = mark.map(|server| &server.url) == revision(routes).ok()?.as_ref();
        is_current.then(|| {
            let middlewares = faults("middleware", &self.middlewares, &routes.middlewares, Middleware::eq);
            let services = faults("service", &self.services, &routes.services, Service::is_loaded_as);
            faults("router", &self.routers, &routes.routers, Router::is_loaded_as).chain(middlewares).chain(services).collect()
        })
    }
}

fn faults<T>(kind: &str, loaded: &BTreeMap<String, Loaded<T>>, stated: &BTreeMap<String, T>, is_loaded_as: fn(&T, &T) -> bool) -> impl Iterator<Item = Fault> {
    stated.iter().filter_map(move |(id, wanted)| match loaded.get(&provided(id)) {
        Some(Loaded { error, .. }) if !error.is_empty() => Some(Fault::Refused(format!("{kind} {id}: {}", error.join(", ")))),
        Some(Loaded { stated: Some(held), .. }) if is_loaded_as(wanted, held) => None,
        Some(_) => Some(Fault::Displaced(format!("another file states {kind} {id} in another way, and that one counts"))),
        None => Some(Fault::Displaced(format!("{kind} {id} is absent"))),
    })
}

impl Router {
    fn is_loaded_as(&self, held: &Self) -> bool {
        let chain = |router: &Self| router.middlewares.iter().map(|name| qualified(name)).collect::<Vec<_>>();
        (self.entry_points.is_empty() || self.entry_points == held.entry_points)
            && (self.priority == 0 || self.priority == held.priority)
            && (self.tls.is_none() || self.tls == held.tls)
            && (&self.rule, qualified(&self.service)) == (&held.rule, qualified(&held.service))
            && chain(held).ends_with(&chain(self))
    }
}

impl Service {
    fn is_loaded_as(&self, held: &Self) -> bool {
        let transport = |service: &Self| service.load_balancer.servers_transport.as_deref().map(qualified);
        self.load_balancer.servers == held.load_balancer.servers && transport(self) == transport(held)
    }
}

fn provided(id: &str) -> String { format!("{id}{FILE_PROVIDER}") }

fn qualified(name: &str) -> String { name.split_once('@').map_or_else(|| provided(name), |_| name.to_owned()) }

// --- [UPSTREAMS]

impl LoadedConfiguration {
    pub(super) fn upstreams_of(&self, routers: impl IntoIterator<Item: AsRef<str>>) -> impl Iterator<Item = SocketAddr> {
        let services = routers.into_iter().filter_map(move |id| {
            let router = self.routers.get(&provided(id.as_ref()))?.stated.as_ref()?;
            self.services.get(&qualified(&router.service))?.stated.as_ref()
        });
        services.flat_map(|service| service.load_balancer.upstreams())
    }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        let services = self.services.iter().filter(|(id, _)| id.ends_with(FILE_PROVIDER)).filter_map(|(_, active)| active.stated.as_ref());
        services.flat_map(|service| service.load_balancer.upstreams())
    }
}
