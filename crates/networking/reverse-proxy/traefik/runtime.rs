use std::collections::{BTreeMap, BTreeSet};

use hex::FromHex;
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use zirbana_certificates::Certificate;

use super::certificates::ServedCertificate;
use super::configuration::{File, Marker, decode, endpoint, normalize_hostname, owner};
use super::routes::{Endpoint, Http, Route, Routes};
use super::startup::EntryPoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Element {
    #[serde(default, rename = "error")]
    errors: Vec<String>,
    #[serde(default, rename = "serverStatus")]
    statuses: BTreeMap<String, String>,
}

#[derive(Debug)]
struct LoadedFile {
    marker: Option<Marker>,
    digest: [u8; 32],
}

impl LoadedFile {
    const fn routes(&self) -> Option<&Routes> { if let Some(Marker::Routes(routes)) = &self.marker { Some(routes) } else { None } }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct LoadedConfiguration {
    #[serde(rename = "udpServices", deserialize_with = "files")]
    files: BTreeMap<String, LoadedFile>,
    #[serde(skip)]
    pub entry_points: BTreeSet<String>,
    #[serde(skip)]
    pub(super) certificates: Vec<ServedCertificate>,
    #[serde(skip)]
    pub(super) held: Vec<Certificate>,
    #[serde(flatten)]
    sections: BTreeMap<String, BTreeMap<String, Element>>,
}

impl LoadedConfiguration {
    pub(super) fn with_listings(self, entry_points: BTreeSet<String>, certificates: Vec<ServedCertificate>, held: Vec<Certificate>) -> Self { Self { entry_points, certificates, held, ..self } }

    pub fn files(&self) -> impl Iterator<Item = &str> { self.files.iter().filter(|(_, file)| matches!(file.marker, None | Some(Marker::Routes(_)))).map(|(file, _)| file.as_str()) }
    pub fn routes(&self, file: &str) -> Option<&Routes> { self.files.get(file).and_then(LoadedFile::routes) }
    pub fn serves(&self, file: &str, routes: &Routes) -> bool { self.holds(file, routes.file(file).as_ref()) && self.issues(routes).next().is_none() }

    pub(super) fn markers(&self) -> impl Iterator<Item = &Marker> { self.files.values().filter_map(|file| file.marker.as_ref()) }
    pub(super) fn holds(&self, file: &str, stated: Option<&File>) -> bool { self.files.get(file).map(|loaded| loaded.digest) == stated.map(|stated| stated.digest) }

    pub(super) fn issues(&self, routes: &Routes) -> impl Iterator<Item = String> {
        let shadowed = routes.iter().filter(|(name, route)| self.route(name) != Some(*route)).map(|(name, _)| format!("another file states {name}"));
        let failing = self.elements().filter(|(name, _)| routes.get(owner(name)).is_some());
        failing.flat_map(|(name, element)| element.errors.iter().map(move |error| format!("{name}: {error}"))).chain(shadowed)
    }

    // --- [ROUTES]

    pub fn is_enabled(&self, route: &str) -> bool { self.route(route).is_some() && self.elements().all(|(name, element)| owner(name) != route || element.errors.is_empty()) }

    pub fn revisions(&self, route: &str) -> BTreeSet<&str> {
        let led = self.route(route).into_iter().flat_map(|route| &route.revisions).filter(|(_, revision)| !revision.backends.is_empty());
        led.map(|(label, _)| label.as_str()).collect()
    }

    pub fn routes_host(&self, entry_point: EntryPoint<'_>, host: &str) -> bool {
        let host = Some(normalize_hostname(host));
        let mut routes = self.files.values().filter_map(LoadedFile::routes).flat_map(Routes::iter).filter(|(_, route)| route.entry_point.name == entry_point.name);
        routes.any(|(name, route)| route.http.as_ref().and_then(|Http { host, .. }| host.as_deref()).map(normalize_hostname) == host && self.is_enabled(name))
    }

    pub(super) fn orders_certificates(&self) -> bool { self.sections.values().any(|elements| elements.contains_key("acme-http@internal")) }

    fn elements(&self) -> impl Iterator<Item = (&str, &Element)> { self.sections.values().flatten().filter_map(|(name, element)| Some((name.strip_suffix("@file")?, element))) }

    fn route(&self, name: &str) -> Option<&Route> {
        let stating = self.files.iter().filter_map(|(file, loaded)| Some((file, loaded.routes()?.get(name)?)));
        stating.min_by_key(|(file, _)| format!("{file}.yml")).map(|(_, route)| route)
    }

    // --- [BACKENDS]

    pub fn endpoints(&self) -> BTreeSet<Endpoint> { self.reported(|_| true) }
    pub fn unhealthy(&self) -> BTreeSet<Endpoint> { self.reported(|status| status != "UP") }

    fn reported(&self, is_meant: impl Fn(&str) -> bool) -> BTreeSet<Endpoint> {
        let reported = self.elements().flat_map(|(_, element)| &element.statuses).filter(|(_, status)| is_meant(status));
        reported.filter_map(|(server, _)| endpoint(server)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn files<'de, D: Deserializer<'de>>(services: D) -> Result<BTreeMap<String, LoadedFile>, D::Error> {
    let services = BTreeMap::<String, Value>::deserialize(services)?;
    let files = services.iter().filter_map(|(name, service)| {
        let address = |server: usize| service.pointer(&format!("/loadBalancer/servers/{server}/address"))?.as_str();
        let digest = FromHex::from_hex(address(1)?).ok()?;
        Some((name.strip_suffix("@file")?.to_owned(), LoadedFile { marker: decode(address(0)?.as_bytes()).ok(), digest }))
    });
    Ok(files.collect())
}
