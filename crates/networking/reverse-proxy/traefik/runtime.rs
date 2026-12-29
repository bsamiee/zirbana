use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::SignedDuration;
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use super::configuration::{Middleware, Router, Routes, Service, host_rule, normalize_hostname};
use super::health::{Unreadiness, UnreadyBackend};
use super::routes::Endpoint;
use super::startup::EntryPoint;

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
    #[serde(default, rename = "serverStatus")]
    servers: BTreeMap<String, String>,
}

impl<T> Loaded<T> {
    fn active(&self) -> Option<&T> { self.configuration.as_ref().filter(|_| self.errors.is_empty()) }
}

#[derive(Debug, Clone)]
pub(super) enum ConfigurationIssue {
    Rejected(String),
    Pending(String),
}

impl ConfigurationIssue {
    pub(super) fn into_reason(self) -> String {
        match self {
            Self::Rejected(reason) | Self::Pending(reason) => reason,
        }
    }
}

impl LoadedConfiguration {
    // --- [ROUTES]

    #[must_use]
    pub fn routed_service(&self, route: &str) -> Option<&str> { self.routers.get(route).and_then(Loaded::active).map(|router| without_provider(&router.service)) }

    #[must_use]
    pub fn routes_host(&self, entry_point: EntryPoint<'_>, host: &str) -> bool {
        let rule = host_rule(&normalize_hostname(host));
        let mut active = self.routers.values().filter_map(Loaded::active);
        active.any(|router| !router.service.ends_with("@internal") && router.entry_points.contains(entry_point.name) && router.rule.starts_with(&rule))
    }

    // --- [FILES]

    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.services.iter().filter_map(|(name, loaded)| {
            let file = name.strip_suffix(".yml")?;
            let marker = match loaded.configuration.as_ref()? {
                Service::LoadBalancer { servers, .. } => servers.iter().exactly_one().ok(),
                Service::Weighted { .. } => None,
            }?;
            (marker.url.len() == 2 * Sha256::output_size() && marker.url.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(file)
        })
    }

    #[must_use]
    pub fn serves(&self, file: &str, routes: &Routes) -> bool { self.issues(file, routes).is_some_and(|issues| issues.is_empty()) }

    #[must_use]
    pub fn routes(&self, recorded: &Routes, installed: &Routes) -> Routes {
        let routers = reported(&self.routers, &recorded.routers, installed.routers.keys().map(String::as_str), Router::is_loaded_as);
        let services = installed.services.keys().map(String::as_str).merge(self.services_of(routers.keys()).into_keys());
        let services = reported(&self.services, &recorded.services, services, Service::is_loaded_as);
        let transports = services.values().filter_map(|service| match service {
            Service::LoadBalancer { servers_transport: Some(name), .. } => {
                let name = without_provider(name);
                Some((name.to_owned(), recorded.transports.get(name).or_else(|| installed.transports.get(name))?.clone()))
            }
            Service::LoadBalancer { servers_transport: None, .. } | Service::Weighted { .. } => None,
        });
        let middlewares = reported(&self.middlewares, &recorded.middlewares, installed.middlewares.keys().map(String::as_str), Middleware::eq);
        let transports = transports.collect();
        Routes { routers, middlewares, services, transports }
    }

    pub(super) fn issues(&self, file: &str, routes: &Routes) -> Option<Vec<ConfigurationIssue>> {
        let loaded = self.services.get(&Routes::file_name(file)).map(|marker| marker.configuration.as_ref());
        (loaded == routes.marker().ok()?.as_ref().map(Some)).then(|| {
            let middlewares = issues("middleware", &self.middlewares, &routes.middlewares, Middleware::eq);
            let services = issues("service", &self.services, &routes.services, Service::is_loaded_as);
            issues("router", &self.routers, &routes.routers, Router::is_loaded_as).chain(middlewares).chain(services).collect()
        })
    }

    // --- [BACKENDS]

    fn services_of(&self, routes: impl IntoIterator<Item: AsRef<str>>) -> BTreeMap<&str, &Service> {
        let mut pending = routes.into_iter().filter_map(|name| Some(self.routers.get(name.as_ref())?.configuration.as_ref()?.service.as_str())).collect::<Vec<_>>();
        let mut visited = BTreeMap::new();
        while let Some(name) = pending.pop().map(without_provider) {
            if let Some(service) = self.services.get(name).and_then(|loaded| loaded.configuration.as_ref())
                && visited.try_insert(name, service).is_ok()
                && let Service::Weighted { services, .. } = service
            {
                pending.extend(services.iter().map(|child| child.name.as_str()));
            }
        }
        visited
    }

    pub(super) fn endpoints_of(&self, routes: impl IntoIterator<Item: AsRef<str>>) -> impl Iterator<Item = Endpoint> { self.services_of(routes).into_values().flat_map(Service::endpoints) }

    pub(super) fn endpoints(&self) -> impl Iterator<Item = Endpoint> { self.services.values().filter_map(|loaded| loaded.configuration.as_ref()).flat_map(Service::endpoints) }

    pub(super) fn unhealthy(&self, routes: &Routes) -> Vec<UnreadyBackend> {
        let reported = routes.targets().map(|(service, endpoint, health)| {
            let url = format!("http://{endpoint}");
            let status = self.services.get(service).and_then(|loaded| loaded.servers.get(&url).cloned());
            UnreadyBackend { request: health.request(endpoint), reason: Unreadiness::Reported(status) }
        });
        reported.filter(|backend| !matches!(&backend.reason, Unreadiness::Reported(Some(status)) if status == "UP")).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn from_files<'wire, D, T>(deserializer: D) -> Result<BTreeMap<String, Loaded<T>>, D::Error>
where
    D: Deserializer<'wire>,
    T: Deserialize<'wire>,
{
    Ok(BTreeMap::<String, Loaded<T>>::deserialize(deserializer)?.into_iter().filter_map(|(name, loaded)| Some((name.strip_suffix("@file")?.to_owned(), loaded))).collect())
}

pub(super) fn without_provider(name: &str) -> &str { name.strip_suffix("@file").unwrap_or(name) }

// --- [COMPARISON]

fn issues<T>(kind: &str, loaded: &BTreeMap<String, Loaded<T>>, expected: &BTreeMap<String, T>, is_loaded_as: fn(&T, &T) -> bool) -> impl Iterator<Item = ConfigurationIssue> {
    expected.iter().filter_map(move |(name, expected)| match loaded.get(name) {
        Some(Loaded { errors, .. }) if !errors.is_empty() => Some(ConfigurationIssue::Rejected(format!("{kind} {name}: {}", errors.join(", ")))),
        Some(Loaded { configuration: Some(active), .. }) if is_loaded_as(expected, active) => None,
        Some(_) => Some(ConfigurationIssue::Pending(format!("{kind} {name} loaded with a different configuration"))),
        None => Some(ConfigurationIssue::Pending(format!("{kind} {name} is absent"))),
    })
}

fn reported<'recorded, T: Clone>(
    loaded: &BTreeMap<String, Loaded<T>>,
    recorded: &'recorded BTreeMap<String, T>,
    names: impl Iterator<Item = &'recorded str>,
    is_loaded_as: fn(&T, &T) -> bool,
) -> BTreeMap<String, T> {
    let names = recorded.keys().map(String::as_str).merge(names).dedup();
    let active = names.filter_map(|name| Some((name, loaded.get(name)?.active()?)));
    active.map(|(name, active)| (name.to_owned(), recorded.get(name).filter(|expected| is_loaded_as(expected, active)).unwrap_or(active).clone())).collect()
}

impl Router {
    fn is_loaded_as(&self, active: &Self) -> bool {
        let timeout = |router: &Self| router.responding_timeouts.as_ref()?.read_timeout.as_deref()?.parse::<SignedDuration>().ok();
        (self.entry_points.is_empty() || self.entry_points == active.entry_points)
            && self.priority == active.priority
            && self.tls == active.tls
            && (self.responding_timeouts == active.responding_timeouts || timeout(self).is_some_and(|expected| Some(expected) == timeout(active)))
            && self.rule == active.rule
            && without_provider(&self.service) == without_provider(&active.service)
            && active.middlewares.iter().map(|name| without_provider(name)).eq(self.middlewares.iter().map(|name| without_provider(name)))
    }
}

impl Service {
    fn is_loaded_as(&self, active: &Self) -> bool {
        match (self, active) {
            (Self::LoadBalancer { servers, servers_transport, health_check }, Self::LoadBalancer { servers: active, servers_transport: transport, health_check: probe }) =>
                servers == active && servers_transport.as_deref().map(without_provider) == transport.as_deref().map(without_provider) && health_check == probe,
            (Self::Weighted { services, health_check }, Self::Weighted { services: active, health_check: probe }) =>
                health_check == probe
                    && services.len() == active.len()
                    && services.iter().zip(active).all(|(expected, active)| (expected.name.as_str(), expected.weight) == (without_provider(&active.name), active.weight)),
            (Self::LoadBalancer { .. }, Self::Weighted { .. }) | (Self::Weighted { .. }, Self::LoadBalancer { .. }) => false,
        }
    }
}
