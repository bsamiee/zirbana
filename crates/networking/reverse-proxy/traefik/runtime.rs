use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::chain;
use jiff::SignedDuration;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::configuration::{Configuration, Marker, decode, endpoint, normalize_hostname, owner};
use super::routes::{Endpoint, Http, Routes};
use super::startup::EntryPoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Element {
    #[serde(default, rename = "error")]
    errors: Vec<String>,
    #[serde(default, rename = "serverStatus")]
    statuses: BTreeMap<String, String>,
    #[serde(flatten)]
    configuration: Value,
}

impl Element {
    fn servers(&self) -> impl Iterator<Item = &str> {
        let servers = self.configuration.get("loadBalancer").and_then(|balancer| balancer.get("servers")?.as_array());
        servers.into_iter().flatten().filter_map(|server| server.get("url").or_else(|| server.get("address"))?.as_str())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LoadedConfiguration {
    routers: BTreeMap<String, Element>,
    middlewares: BTreeMap<String, Element>,
    services: BTreeMap<String, Element>,
    tcp_routers: BTreeMap<String, Element>,
    tcp_services: BTreeMap<String, Element>,
    #[serde(rename = "udpServices", deserialize_with = "markers")]
    pub(super) files: BTreeMap<String, Marker>,
}

impl LoadedConfiguration {
    // --- [FILES]

    pub(super) fn routes(&self, file: &str) -> Option<&Routes> { self.files.get(file).and_then(Marker::routes) }

    pub fn files(&self) -> impl Iterator<Item = &str> { self.files.iter().filter(|(_, marker)| matches!(marker, Marker::Routes(_) | Marker::Unreadable)).map(|(file, _)| file.as_str()) }

    pub fn is_readable(&self, file: &str) -> bool { self.routes(file).is_some() }

    pub fn serves(&self, file: &str, routes: &Routes) -> bool {
        let is_unreadable = self.files.get(file) == Some(&Marker::Unreadable);
        !is_unreadable && self.routes(file) == Some(routes).filter(|routes| !routes.is_empty()) && self.issues(routes).is_empty()
    }

    pub fn configuration(&self, Configuration { http, tcp }: &Configuration) -> Configuration {
        let http = reported(http, &[("routers", &self.routers), ("middlewares", &self.middlewares), ("services", &self.services)]);
        Configuration { http, tcp: reported(tcp, &[("routers", &self.tcp_routers), ("services", &self.tcp_services)]) }
    }

    pub(super) fn issues(&self, routes: &Routes) -> Vec<String> {
        let stated = routes.configuration();
        let loaded = self.configuration(&stated);
        let loaded = loaded.elements().collect::<BTreeMap<_, _>>();
        let differing =
            stated.elements().filter(|(name, element)| loaded.get(name) != Some(element)).map(|((section, name), _)| format!("{name} is absent from its {section}, or another file states it"));
        let elements = chain!(&self.routers, &self.middlewares, &self.services, &self.tcp_routers, &self.tcp_services);
        let own = elements.filter(|(name, _)| name.strip_suffix("@file").is_some_and(|name| routes.get(owner(name)).is_some()));
        own.flat_map(|(name, element)| element.errors.iter().map(move |error| format!("{name}: {error}"))).chain(differing).collect()
    }

    // --- [ROUTES]

    pub fn is_enabled(&self, route: &str) -> bool {
        let router = format!("{route}@file");
        [&self.routers, &self.tcp_routers].into_iter().any(|routers| routers.get(&router).is_some_and(|router| router.errors.is_empty()))
    }

    pub fn revisions(&self, route: &str) -> BTreeSet<&str> {
        let led = self.files.values().filter_map(|marker| marker.routes()?.get(route)).flat_map(|route| &route.revisions);
        led.filter(|(_, revision)| !revision.backends.is_empty()).map(|(label, _)| label.as_str()).collect()
    }

    pub fn routes_host(&self, entry_point: EntryPoint<'_>, host: &str) -> bool {
        let host = Some(normalize_hostname(host));
        let mut routes = self.files.values().filter_map(Marker::routes).flat_map(Routes::iter).filter(|(_, route)| route.entry_point.name == entry_point.name);
        routes.any(|(name, route)| route.http.as_ref().and_then(|Http { host, .. }| host.as_deref()).map(normalize_hostname) == host && self.is_enabled(name))
    }

    pub(super) fn orders_certificates(&self) -> bool { self.routers.contains_key("acme-http@internal") }

    // --- [BACKENDS]

    pub fn endpoints(&self) -> BTreeSet<Endpoint> { iter::chain(self.services.values(), self.tcp_services.values()).flat_map(Element::servers).filter_map(endpoint).collect() }

    pub(super) fn status(&self, route: &str, backend: &Endpoint) -> Option<&str> {
        let services = iter::chain(&self.services, &self.tcp_services).filter(|(name, _)| owner(name) == route);
        let reported = services.flat_map(|(_, service)| &service.statuses).filter(|(server, _)| endpoint(server).as_ref() == Some(backend));
        reported.map(|(_, status)| status.as_str()).max_by_key(|status| *status != "UP")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn markers<'de, D: Deserializer<'de>>(services: D) -> Result<BTreeMap<String, Marker>, D::Error> {
    let services = BTreeMap::<String, Element>::deserialize(services)?;
    let unreadable = |marker: &[u8]| decode::<Value>(marker).ok()?.get("routes").map(|_| Marker::Unreadable);
    let markers = services.iter().filter_map(|(name, service)| {
        let marker = service.servers().next()?.as_bytes();
        Some((name.strip_suffix("@file")?.to_owned(), decode(marker).ok().or_else(|| unreadable(marker))?))
    });
    Ok(markers.collect())
}

fn reported(stated: &BTreeMap<String, BTreeMap<String, Value>>, loaded: &[(&str, &BTreeMap<String, Element>)]) -> BTreeMap<String, BTreeMap<String, Value>> {
    let sections = loaded.iter().filter_map(|(section, loaded)| {
        let elements = stated.get(*section)?.iter().filter_map(|(name, stated)| Some((name.clone(), as_stated(stated, Some(&loaded.get(&format!("{name}@file"))?.configuration)))));
        Some(((*section).to_owned(), elements.collect()))
    });
    stated.clone().into_iter().chain(sections).collect()
}

fn as_stated(stated: &Value, loaded: Option<&Value>) -> Value {
    let is_same_time = |one: &str, other: &str| one.parse::<SignedDuration>().is_ok_and(|one| other.parse::<SignedDuration>().is_ok_and(|other| one == other));
    match (stated, loaded) {
        (Value::Object(stated), Some(Value::Object(loaded))) => stated.iter().map(|(key, stated)| (key.clone(), as_stated(stated, loaded.get(key)))).collect(),
        (Value::Array(stated), Some(Value::Array(loaded))) if stated.len() == loaded.len() => iter::zip(stated, loaded).map(|(stated, loaded)| as_stated(stated, Some(loaded))).collect(),
        (Value::Array(items), None) if items.is_empty() => stated.clone(),
        (Value::String(one), Some(Value::String(other))) if is_same_time(one, other) => stated.clone(),
        (_, loaded) => loaded.cloned().unwrap_or_default(),
    }
}
