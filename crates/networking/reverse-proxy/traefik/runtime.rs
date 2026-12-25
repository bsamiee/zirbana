use core::net::SocketAddr;
use std::collections::BTreeMap;

use serde::Deserialize;

use super::configuration::{LoadBalancer, Middleware, Router, Routes, Service};
use super::{FILE_PROVIDER, router_prefix};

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
    status: Status,
    #[serde(default)]
    error: Vec<String>,
}

#[derive(Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Enabled,
    #[default]
    #[serde(other)]
    Unavailable,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ROUTES]

impl LoadedConfiguration {
    #[must_use]
    pub fn routes_host(&self, entry_point: &str, host: &str) -> bool {
        let prefix = router_prefix(entry_point, host);
        self.routers.iter().any(|(id, active)| id.ends_with(FILE_PROVIDER) && id.starts_with(&prefix) && active.status == Status::Enabled)
    }

    #[must_use]
    pub fn has(&self, routes: &Routes) -> bool { self.faults(routes).next().is_none() }

    pub(super) fn faults(&self, routes: &Routes) -> impl Iterator<Item = String> {
        faults("router", &self.routers, &routes.routers, Router::is_loaded_as)
            .chain(faults("middleware", &self.middlewares, &routes.middlewares, Middleware::eq))
            .chain(faults("service", &self.services, &routes.services, Service::is_loaded_as))
    }

    pub(super) fn revision(&self, document: &str) -> Option<&str> {
        let mark = self.services.get(&provided(document))?.stated.as_ref()?;
        mark.load_balancer.servers.first().map(|server| server.url.as_str())
    }
}

fn faults<T>(kind: &str, loaded: &BTreeMap<String, Loaded<T>>, stated: &BTreeMap<String, T>, is_loaded_as: fn(&T, &T) -> bool) -> impl Iterator<Item = String> {
    stated.iter().filter_map(move |(id, wanted)| match loaded.get(&provided(id)) {
        Some(Loaded { stated: Some(held), status: Status::Enabled, .. }) if is_loaded_as(wanted, held) => None,
        Some(Loaded { error, .. }) if !error.is_empty() => Some(format!("{kind} {id}: {}", error.join(", "))),
        Some(_) => Some(format!("{kind} {id} has other settings, from another file that states it or from its entry point")),
        None => Some(format!("{kind} {id} is absent")),
    })
}

impl Router {
    fn is_loaded_as(&self, held: &Self) -> bool {
        let wanted = Self {
            entry_points: Some(&self.entry_points).filter(|names| !names.is_empty()).unwrap_or(&held.entry_points).clone(),
            priority: Some(self.priority).filter(|priority| *priority != 0).unwrap_or(held.priority),
            responding_timeouts: held.responding_timeouts.clone(),
            ..self.qualified()
        };
        wanted == held.qualified()
    }

    fn qualified(&self) -> Self { Self { service: qualified(&self.service), middlewares: self.middlewares.iter().map(|name| qualified(name)).collect(), ..self.clone() } }
}

impl Service {
    fn is_loaded_as(&self, held: &Self) -> bool { self.qualified() == held.qualified() }

    fn qualified(&self) -> Self {
        let LoadBalancer { servers_transport, .. } = &self.load_balancer;
        Self { load_balancer: LoadBalancer { servers_transport: servers_transport.as_deref().map(qualified), ..self.load_balancer.clone() } }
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
