use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use http::Method;
use zirbana::app::process::{Probe, Ready};
use zirbana::names::Name;
use zirbana_docker::containers::files::{FileOwner, Upload};
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, Backend, Endpoint, Proxy, Route, RouteError, Routes};

use super::ServiceTarget;
use super::containers::ServiceContainer;
use crate::DeploymentError;
use crate::host::ownership::NAMESPACE;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/etc/traefik/dynamic";

pub(super) const ADMINISTRATION: Administration = Administration { .. };

const STARTUP: Startup<'static> = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &[], .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Overwrites {
    Refused,
    Allowed,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Front<'front> {
    pub(super) name: &'front Name,
    pub(super) listen: NonZero<u16>,
    pub(super) upstream: NonZero<u16>,
    pub(super) overwrites: Overwrites,
}

impl<'front> Front<'front> {
    fn entry_point(self) -> EntryPoint<'front> { EntryPoint { name: self.name.as_ref(), port: self.listen.get(), sanitizes_path: false, read_timeout: Some(Duration::ZERO), .. } }

    fn route(self, path: Option<&'front str>) -> Route<'front> {
        let endpoint = Endpoint::Name { host: self.name.to_string(), port: self.upstream };
        Route { entry_point: self.entry_point(), path, backends: vec![Backend { endpoint, .. }], .. }
    }

    fn create_only(self) -> Option<Route<'front>> {
        let request_headers = BTreeMap::from([("If-None-Match".to_owned(), "*".to_owned())]);
        match self.overwrites {
            Overwrites::Allowed => None,
            Overwrites::Refused => Some(Route { methods: vec![Method::PUT, Method::POST], request_headers, ..self.route(None) }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn ready() -> (NonZero<u16>, Ready<NonZero<u16>>) { (ADMINISTRATION.port, Ready { probe: Probe::Exec(STARTUP.healthcheck()), .. }) }

pub(super) fn container() -> ServiceContainer {
    let (port, ready) = ready();
    ServiceContainer { command: STARTUP.command(), port, ready, .. }
}

pub(super) fn listeners<'front>(fronts: impl IntoIterator<Item = Front<'front>>) -> Result<(Vec<String>, Upload), RouteError> {
    let fronts = fronts.into_iter().collect::<Vec<_>>();
    let routes = Routes::new(fronts.iter().flat_map(|front| iter::once(front.route(None)).chain(front.create_only())))?;
    let upload = Upload { path: format!("{DIRECTORY}/fronts.yml"), owner: FileOwner::Ids(0, 0), bytes: routes.render()?.into(), .. };
    Ok((fronts.iter().flat_map(|front| front.entry_point().arguments()).collect(), upload))
}

// --- [BUCKETS]

fn serving(target: ServiceTarget<'_>) -> Proxy<Container<'_>> {
    let host = Container { docker: target.docker, namespace: NAMESPACE, id: target.container(), concurrency: target.bound };
    Proxy { host, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}

fn bucket_file(front: &Name, bucket: &str) -> String { format!("{front}_{bucket}") }

async fn close(proxy: &Proxy<Container<'_>>, files: &BTreeSet<String>) -> Result<(), DeploymentError> {
    let nothing = Routes::default();
    proxy.install(files.iter().map(|file| (file.as_str(), &nothing)), Ready::within().into()).await?;
    Ok(())
}

pub(super) async fn lock<'buckets>(target: ServiceTarget<'_>, front: &Name, buckets: impl IntoIterator<Item = &'buckets str>) -> Result<(), DeploymentError> {
    close(&serving(target), &buckets.into_iter().map(|bucket| bucket_file(front, bucket)).collect()).await
}

pub(super) async fn unlock<'buckets>(target: ServiceTarget<'_>, front: Front<'_>, buckets: impl IntoIterator<Item = &'buckets str>) -> Result<(), DeploymentError> {
    let opening = buckets.into_iter().map(|bucket| Ok((bucket_file(front.name, bucket), Routes::new([front.route(Some(&format!("/{bucket}")))])?)));
    let opening = opening.collect::<Result<BTreeMap<_, _>, RouteError>>()?;
    let proxy = serving(target);
    let loaded = proxy.loaded().await?;
    let missing = opening.iter().filter(|(file, routes)| !loaded.serves(file, routes)).map(|(file, routes)| (file.as_str(), routes));
    proxy.install(missing, Ready::within().into()).await?;
    Ok(())
}

pub(super) async fn retire(target: ServiceTarget<'_>, front: &Name, buckets: &BTreeSet<&str>, fronts: &BTreeSet<&str>) -> Result<(), DeploymentError> {
    let proxy = serving(target);
    let loaded = proxy.loaded().await?;
    let is_retired = |file: &str| file.split_once('_').is_some_and(|(owner, bucket)| !fronts.contains(owner) || owner == front.as_ref() && !buckets.contains(bucket));
    close(&proxy, &loaded.files().filter(|file| is_retired(file)).map(str::to_owned).collect()).await
}
