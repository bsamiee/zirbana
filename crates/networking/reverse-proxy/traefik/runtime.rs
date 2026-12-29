use core::net::SocketAddr;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::SignedDuration;
use serde::{Deserialize, Deserializer};
use sha2::{Digest, Sha256};

use super::RouteError;
use super::configuration::{Endpoint, Middleware, Router, Routes, Server, Service, host_rule, normalize_hostname};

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

pub(super) enum ConfigurationIssue {
    Rejected(String),
    Pending(String),
}

impl LoadedConfiguration {
    // --- [ROUTES]

    #[must_use]
    pub fn routed_service(&self, name: &str) -> Option<&str> {
        self.routers.get(name).filter(|router| router.errors.is_empty())?.configuration.as_ref().map(|router| without_file_provider(&router.service))
    }

    #[must_use]
    pub fn routes_host(&self, entry_point: &str, host: &str) -> bool {
        let rule = host_rule(&normalize_hostname(host));
        let active = self.routers.values().filter(|router| router.errors.is_empty()).filter_map(|router| router.configuration.as_ref());
        active.filter(|router| !router.service.ends_with("@internal")).any(|router| router.entry_points.contains(entry_point) && router.rule.starts_with(&rule))
    }

    #[must_use]
    pub fn serves(&self, file: &str, routes: &Routes) -> bool { revision_service(routes).is_ok_and(|revision| self.issues(file, routes, revision.as_ref()).is_some_and(|issues| issues.is_empty())) }

    #[must_use]
    pub fn healthy(&self, routes: &Routes) -> bool {
        routes.services.iter().all(|(name, service)| {
            let monitored = match service {
                Service::LoadBalancer { servers, health_check: Some(_), .. } => servers.as_slice(),
                Service::Weighted { health_check: Some(_), .. } => &[],
                Service::LoadBalancer { health_check: None, .. } | Service::Weighted { health_check: None, .. } => return true,
            };
            self.services.get(name).is_some_and(|active| {
                active.errors.is_empty()
                    && active.configuration.as_ref().is_some_and(|held| service.is_loaded_as(held))
                    && monitored.iter().all(|server| active.servers.get(&server.url).is_some_and(|status| status == "UP"))
            })
        })
    }

    // --- [CONFIGURATION]

    #[must_use]
    pub fn configuration(&self, recorded: &Routes, installed: &Routes) -> Routes {
        let routers = configuration(&self.routers, &recorded.routers, installed.routers.keys().map(String::as_str), Router::is_loaded_as);
        let linked = self.services_of(routers.keys());
        let names = installed.services.keys().map(String::as_str).merge(linked.into_keys());
        let services = configuration(&self.services, &recorded.services, names, Service::is_loaded_as);
        let transports = services
            .values()
            .filter_map(|service| match service {
                Service::LoadBalancer { servers_transport: Some(name), .. } => {
                    let id = without_file_provider(name);
                    Some((id.to_owned(), recorded.transports.get(id).or_else(|| installed.transports.get(id))?.clone()))
                }
                Service::LoadBalancer { servers_transport: None, .. } | Service::Weighted { .. } => None,
            })
            .collect();
        Routes { routers, middlewares: configuration(&self.middlewares, &recorded.middlewares, installed.middlewares.keys().map(String::as_str), Middleware::eq), services, transports }
    }

    pub(super) fn previous(&self, file: &str, installed: Routes, next: &Routes) -> Routes {
        self.services
            .get(&configuration_file(file))
            .filter(|_| !self.serves(file, &installed))
            .map(|_| {
                let mut live = self.configuration(next, &installed);
                let unqualify = |name: &mut String| name.truncate(without_file_provider(name).len());
                live.routers.values_mut().for_each(|router| {
                    unqualify(&mut router.service);
                    router.middlewares.iter_mut().for_each(unqualify);
                    if let Some(time) = router.responding_timeouts.as_mut().and_then(|limits| limits.read_timeout.as_mut())
                        && let Ok(duration) = time.parse::<SignedDuration>()
                    {
                        *time = format!("{}ns", duration.as_nanos());
                    }
                });
                live.services.values_mut().for_each(|service| match service {
                    Service::LoadBalancer { servers_transport, .. } => servers_transport.iter_mut().for_each(unqualify),
                    Service::Weighted { services, .. } => services.iter_mut().for_each(|child| unqualify(&mut child.name)),
                });
                live
            })
            .filter(|live| self.serves(file, live))
            .unwrap_or(installed)
    }

    pub(super) fn issues(&self, file: &str, routes: &Routes, revision: Option<&Service>) -> Option<Vec<ConfigurationIssue>> {
        let matches = match self.services.get(&configuration_file(file)) {
            Some(mark) => mark.configuration.as_ref().is_some_and(|service| Some(service) == revision),
            None => revision.is_none(),
        };
        matches.then(|| {
            let middlewares = issues("middleware", &self.middlewares, &routes.middlewares, Middleware::eq);
            let services = issues("service", &self.services, &routes.services, Service::is_loaded_as);
            issues("router", &self.routers, &routes.routers, Router::is_loaded_as).chain(middlewares).chain(services).collect()
        })
    }

    // --- [BACKENDS]

    fn services_of(&self, routers: impl IntoIterator<Item: AsRef<str>>) -> BTreeMap<&str, &Service> {
        let mut pending = routers.into_iter().filter_map(|id| Some(self.routers.get(id.as_ref())?.configuration.as_ref()?.service.as_str())).collect::<Vec<_>>();
        let mut visited = BTreeMap::new();
        while let Some(name) = pending.pop().map(without_file_provider) {
            if let Some(service) = self.services.get(name).and_then(|row| row.configuration.as_ref())
                && visited.try_insert(name, service).is_ok()
                && let Service::Weighted { services, .. } = service
            {
                pending.extend(services.iter().map(|child| child.name.as_str()));
            }
        }
        visited
    }

    pub(super) fn endpoints_of(&self, routers: impl IntoIterator<Item: AsRef<str>>) -> impl Iterator<Item = Endpoint> { self.services_of(routers).into_values().flat_map(Service::endpoints) }

    pub fn upstreams(&self) -> impl Iterator<Item = SocketAddr> + '_ { self.services.values().filter_map(|service| service.configuration.as_ref()).flat_map(Service::upstreams) }

    pub fn endpoints(&self) -> impl Iterator<Item = Endpoint> + '_ { self.services.values().filter_map(|service| service.configuration.as_ref()).flat_map(Service::endpoints) }

    // --- [FILES]

    pub fn files(&self) -> impl Iterator<Item = &str> {
        self.services.iter().filter_map(|(name, loaded)| {
            let file = name.strip_suffix(".yml")?;
            let mark = match loaded.configuration.as_ref()? {
                Service::LoadBalancer { servers, .. } => servers.iter().exactly_one().ok(),
                Service::Weighted { .. } => None,
            }?;
            (mark.url.len() == 2 * Sha256::output_size() && mark.url.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(file)
        })
    }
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

pub(super) fn revision_service(routes: &Routes) -> Result<Option<Service>, RouteError> {
    let mark = |file: Vec<u8>| Service::LoadBalancer { servers: vec![Server { url: hex::encode(Sha256::digest(file)) }], servers_transport: None, health_check: None };
    (*routes != Routes::default()).then(|| routes.render().map(mark)).transpose()
}

pub(super) fn render_revision(file: &str, routes: &Routes, revision: Option<Service>) -> Result<Option<Vec<u8>>, RouteError> {
    revision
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

fn configuration<'recorded, T: Clone>(
    loaded: &BTreeMap<String, Loaded<T>>,
    recorded: &'recorded BTreeMap<String, T>,
    names: impl Iterator<Item = &'recorded str>,
    agrees: fn(&T, &T) -> bool,
) -> BTreeMap<String, T> {
    recorded
        .keys()
        .map(String::as_str)
        .merge(names)
        .dedup()
        .filter_map(|key| {
            let found = loaded.get(key).filter(|row| row.errors.is_empty())?.configuration.as_ref()?;
            let reported = recorded.get(key).filter(|expected| agrees(expected, found)).unwrap_or(found);
            Some((key.to_owned(), reported.clone()))
        })
        .collect()
}

impl Router {
    fn is_loaded_as(&self, held: &Self) -> bool {
        let timeout = |router: &Self| router.responding_timeouts.as_ref()?.read_timeout.as_deref()?.parse::<SignedDuration>().ok();
        (self.entry_points.is_empty() || self.entry_points == held.entry_points)
            && (self.priority == 0 || self.priority == held.priority)
            && self.tls == held.tls
            && (self.responding_timeouts == held.responding_timeouts || timeout(self).is_some_and(|expected| Some(expected) == timeout(held)))
            && (&self.rule, without_file_provider(&self.service)) == (&held.rule, without_file_provider(&held.service))
            && held.middlewares.iter().map(|name| without_file_provider(name)).eq(self.middlewares.iter().map(|name| without_file_provider(name)))
    }
}

impl Service {
    fn is_loaded_as(&self, held: &Self) -> bool {
        match (self, held) {
            (Self::LoadBalancer { servers, servers_transport, health_check }, Self::LoadBalancer { servers: active, servers_transport: transport, health_check: probe }) =>
                servers == active && servers_transport.as_deref().map(without_file_provider) == transport.as_deref().map(without_file_provider) && health_check == probe,
            (Self::Weighted { services, health_check }, Self::Weighted { services: active, health_check: probe }) =>
                health_check == probe
                    && services.len() == active.len()
                    && services.iter().zip(active).all(|(wanted, active)| (wanted.name.as_str(), wanted.weight) == (without_file_provider(&active.name), active.weight)),
            (Self::LoadBalancer { .. }, Self::Weighted { .. }) | (Self::Weighted { .. }, Self::LoadBalancer { .. }) => false,
        }
    }
}
