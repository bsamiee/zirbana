use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::SignedDuration;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::configuration::{Middleware, Router, Routes, Section, Server, Service, host_rule, normalize_hostname, reached, without_provider};
use super::health::{Unreadiness, UnreadyBackend};
use super::routes::{Endpoint, attribution};
use super::startup::EntryPoint;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Report {
    routers: BTreeMap<String, Loaded<Router>>,
    middlewares: BTreeMap<String, Loaded<Middleware>>,
    services: BTreeMap<String, Loaded<Service>>,
    tcp_routers: BTreeMap<String, Loaded<Router>>,
    tcp_middlewares: BTreeMap<String, Loaded<Middleware>>,
    tcp_services: BTreeMap<String, Loaded<Service>>,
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

// --- [ISSUES]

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

// --- [CONFIGURATION]

#[derive(Debug)]
struct LoadedSection {
    routers: BTreeMap<String, Loaded<Router>>,
    middlewares: BTreeMap<String, Loaded<Middleware>>,
    services: BTreeMap<String, Loaded<Service>>,
}

impl LoadedSection {
    fn services_of(&self, routes: impl IntoIterator<Item: AsRef<str>>) -> BTreeMap<&str, &Service> {
        let services = routes.into_iter().filter_map(|name| Some(self.routers.get(name.as_ref())?.configuration.as_ref()?.service.as_str()));
        reached(services, |name| self.services.get(name)?.configuration.as_ref())
    }

    fn endpoints(&self) -> impl Iterator<Item = Endpoint> { self.services.values().filter_map(|loaded| loaded.configuration.as_ref()).flat_map(Service::endpoints) }

    fn issues(&self, section: &Section) -> impl Iterator<Item = ConfigurationIssue> {
        let middlewares = issues("middleware", &self.middlewares, &section.middlewares, Middleware::eq);
        let services = issues("service", &self.services, &section.services, Service::is_loaded_as);
        issues("router", &self.routers, &section.routers, Router::is_loaded_as).chain(middlewares).chain(services)
    }

    fn unhealthy(&self, section: &Section) -> impl Iterator<Item = UnreadyBackend> {
        section.monitored().filter_map(|(service, server, health)| {
            let status = self.services.get(service).and_then(|loaded| loaded.servers.get(server.key()).cloned());
            let is_up = status.as_deref() == Some("UP");
            (!is_up).then_some(UnreadyBackend { request: health.request(server, server.endpoint()?), reason: Unreadiness::Reported(status) })
        })
    }

    fn section(&self, recorded: &Section, installed: &Section) -> Section {
        let routers = reported(&self.routers, &recorded.routers, installed.routers.keys().map(String::as_str), Router::is_loaded_as);
        let services = installed.services.keys().map(String::as_str).merge(self.services_of(routers.keys()).into_keys());
        let services = reported(&self.services, &recorded.services, services, Service::is_loaded_as);
        let transports = services.values().filter_map(Service::transport).filter_map(|name| {
            let name = without_provider(name);
            Some((name.to_owned(), recorded.transports.get(name).or_else(|| installed.transports.get(name))?.clone()))
        });
        let middlewares = reported(&self.middlewares, &recorded.middlewares, installed.middlewares.keys().map(String::as_str), Middleware::eq);
        let transports = transports.collect();
        Section { routers, middlewares, services, transports }
    }
}

#[derive(Debug, Deserialize)]
#[serde(from = "Report")]
pub struct LoadedConfiguration {
    http: LoadedSection,
    tcp: LoadedSection,
}

impl From<Report> for LoadedConfiguration {
    fn from(Report { routers, middlewares, services, tcp_routers, tcp_middlewares, tcp_services }: Report) -> Self {
        Self {
            http: LoadedSection { routers: by_name(routers), middlewares: by_name(middlewares), services: by_name(services) },
            tcp: LoadedSection { routers: by_name(tcp_routers), middlewares: by_name(tcp_middlewares), services: by_name(tcp_services) },
        }
    }
}

impl LoadedConfiguration {
    // --- [ROUTES]

    #[must_use]
    pub fn is_enabled(&self, route: &str) -> bool { [&self.http, &self.tcp].iter().any(|section| section.routers.get(route).and_then(Loaded::active).is_some()) }

    #[must_use]
    pub fn revisions(&self, route: &str) -> BTreeSet<&str> {
        let services = [&self.http, &self.tcp].into_iter().flat_map(|section| section.services_of([route]).into_keys());
        services.filter_map(attribution).map(|(_, revision)| revision).collect()
    }

    #[must_use]
    pub fn routes_host(&self, entry_point: EntryPoint<'_>, host: &str) -> bool {
        let rule = host_rule(&normalize_hostname(host));
        let mut active = self.http.routers.values().filter_map(Loaded::active);
        active.any(|router| !router.service.ends_with("@internal") && router.entry_points.contains(entry_point.name) && router.rule.starts_with(&rule))
    }

    pub(super) fn routers(&self) -> impl Iterator<Item = &str> { self.http.routers.keys().map(String::as_str) }

    pub(super) fn orders_certificates(&self) -> bool { self.http.routers.contains_key("acme-http@internal") }

    // --- [FILES]

    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.markers().filter_map(|(name, servers)| {
            let marker = servers.iter().exactly_one().ok()?.key();
            name.strip_suffix(".yml").filter(|_| marker.len() == 2 * Sha256::output_size() && marker.bytes().all(|byte| byte.is_ascii_hexdigit()))
        })
    }

    #[must_use]
    pub fn serves(&self, file: &str, routes: &Routes) -> bool { self.issues(file, routes).is_some_and(|issues| issues.is_empty()) }

    #[must_use]
    pub fn routes(&self, recorded: &Routes, installed: &Routes) -> Routes { Routes { http: self.http.section(&recorded.http, &installed.http), tcp: self.tcp.section(&recorded.tcp, &installed.tcp) } }

    pub(super) fn issues(&self, file: &str, routes: &Routes) -> Option<Vec<ConfigurationIssue>> {
        let marker = (!routes.is_empty()).then(|| routes.marker()).transpose().ok()?;
        let is_loaded = self.is_marked(&Routes::file_name(file), marker.as_ref());
        is_loaded.then(|| self.http.issues(&routes.http).chain(self.tcp.issues(&routes.tcp)).collect())
    }

    pub(super) fn markers(&self) -> impl Iterator<Item = (&str, &[Server])> { self.http.services.iter().filter_map(|(name, loaded)| Some((name.as_str(), loaded.configuration.as_ref()?.servers()))) }

    pub(super) fn is_marked(&self, name: &str, marker: Option<&Service>) -> bool { self.http.services.get(name).map(|loaded| loaded.configuration.as_ref()) == marker.map(Some) }

    // --- [BACKENDS]

    #[must_use]
    pub fn endpoints(&self) -> BTreeSet<Endpoint> { self.http.endpoints().chain(self.tcp.endpoints()).collect() }

    pub(super) fn unhealthy(&self, routes: &Routes) -> Vec<UnreadyBackend> { self.http.unhealthy(&routes.http).chain(self.tcp.unhealthy(&routes.tcp)).collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn by_name<T>(reported: BTreeMap<String, Loaded<T>>) -> BTreeMap<String, Loaded<T>> { reported.into_iter().map(|(name, loaded)| (without_provider(&name).to_owned(), loaded)).collect() }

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
