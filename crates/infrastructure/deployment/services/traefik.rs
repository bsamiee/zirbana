use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerCreateBody;
use http::Method;
use itertools::Itertools;
use zirbana::app::process::{Probe, Ready};
use zirbana::names::Name;
use zirbana::network::INTERNET;
use zirbana::reference::{Address, Segment};
use zirbana_certificates::Certificate;
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::health::{self, Check};
use zirbana_docker::{ContainerSpec, Docker};
use zirbana_object_storage::servers::CREATE_ONLY;
use zirbana_registry::PinnedImage;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::{AliasHeaders, EntryPoint, Startup, Tls, TrustedHeaders};
use zirbana_reverse_proxy::traefik::{Administration, CertificateName, Endpoint, HttpBackend, HttpRoute, Proxy, Revision, Route, RouteError, Routes};

use super::ServiceTarget;
use crate::DeploymentError;
use crate::host::ownership::NAMESPACE;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/etc/traefik/dynamic";

const FRONTS: &str = "fronts";

pub(super) const ADMINISTRATION: Administration = Administration { .. };

const STARTUP: Startup<'static> = Startup { administration: ADMINISTRATION, directory: DIRECTORY, entry_points: &[], .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Overwrites {
    Refused,
    Allowed,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Front<'front> {
    pub(super) name: &'front Name,
    pub(super) listen: NonZero<u16>,
    pub(super) upstream: NonZero<u16>,
    pub(super) overwrites: Overwrites,
    pub(super) tls: Tls = Tls::Disabled,
}

impl<'front> Front<'front> {
    fn entry_point(self) -> EntryPoint<'front> {
        EntryPoint { name: self.name.as_ref(), port: self.listen.get(), tls: self.tls, alias_headers: AliasHeaders::Keep, sanitizes_path: false, read_timeout: None, .. }
    }

    fn route(self, path: Option<&'front str>) -> HttpRoute<'front> {
        let endpoint = Endpoint::Name { host: self.name.to_string(), port: self.upstream };
        let revisions = BTreeMap::from([(self.name.as_ref(), Revision { backends: vec![HttpBackend { endpoint, .. }], .. })]);
        HttpRoute { entry_point: self.entry_point(), path, revisions, .. }
    }

    fn create_only(self) -> Option<HttpRoute<'front>> {
        let (header, value) = CREATE_ONLY;
        let request_headers = BTreeMap::from([(header.to_owned(), Some(value.to_owned()))]);
        match self.overwrites {
            Overwrites::Allowed => None,
            Overwrites::Refused => Some(HttpRoute { methods: vec![Method::PUT, Method::POST], request_headers, ..self.route(None) }),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FRONTS]

pub(crate) fn front(process: &Address) -> String { process.segments().iter().filter_map(Segment::name).format("_").to_string() }

pub(crate) const fn entry_point(front: &str, port: NonZero<u16>) -> EntryPoint<'_> {
    EntryPoint {
        name: front,
        port: port.get(),
        forwarded_headers: &INTERNET,
        trusted_headers: TrustedHeaders::Every,
        appends_peer: false,
        alias_headers: AliasHeaders::Keep,
        removed_headers: &[],
        sanitizes_path: false,
        read_timeout: None,
        ..
    }
}

// --- [CONTAINERS]

pub(super) fn ready() -> (NonZero<u16>, Ready<NonZero<u16>>) { (ADMINISTRATION.port, Ready { probe: Probe::Exec(STARTUP.healthcheck()), .. }) }

pub(super) fn container(target: ServiceTarget<'_>, image: PinnedImage, fronts: &[Front<'_>], certificate: Option<&Certificate>) -> Result<ContainerSpec, RouteError> {
    let fronts = fronts.iter().map(|front| Front { tls: certificate.map_or(front.tls, |_| Tls::Optional), ..*front }).collect::<Vec<_>>();
    let routes = Routes::new(fronts.iter().flat_map(|front| iter::once(front.route(None)).chain(front.create_only())).map(Route::Http))?;
    let certificates = certificate.map(|certificate| (CertificateName::Default, certificate)).into_iter().collect::<Vec<_>>();
    let called = target.stored.member.fronts.iter().map(|(process, &port)| (front(process), port)).collect::<Vec<_>>();
    let entry_points = fronts.iter().map(|front| front.entry_point()).chain(called.iter().map(|(front, port)| entry_point(front, *port))).collect::<Vec<_>>();
    let startup = Startup { entry_points: &entry_points, certificates: &certificates, ..STARTUP };
    let files = iter::once((format!("{DIRECTORY}/{FRONTS}.yml"), routes.render(FRONTS)?.into())).chain(startup.files()?);
    let uploads = files.map(|(path, bytes)| Upload { path, owner: FileOwner::Ids(0, 0), bytes, on_change: UploadChange::Replace, .. }).collect();
    let ports = fronts.iter().map(|front| front.listen).chain(called.iter().map(|(_, port)| *port)).map(|port| (port, Some(port))).collect::<Vec<_>>();
    let stop_timeout = i64::try_from(startup.stop_timeout().as_secs()).ok();
    let body = ContainerCreateBody { cmd: Some(startup.command().into()), stop_timeout, ..ContainerCreateBody::default() };
    let probe = health::Probe { check: Some(Check::Command(startup.healthcheck())), .. };
    Ok(ContainerSpec { probe, uploads, ..ContainerSpec::service(target.project, target.stored.name.as_ref(), image, &ports, body) })
}

// --- [BUCKETS]

pub(crate) fn proxy(docker: &Docker, id: String, concurrency: NonZero<usize>) -> Proxy<Container<'_>> {
    Proxy { host: Container { docker, namespace: NAMESPACE, id, concurrency }, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}

fn serving(target: ServiceTarget<'_>) -> Proxy<Container<'_>> { proxy(target.docker, target.container(), target.bound) }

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
    let opening = buckets.into_iter().map(|bucket| Ok((bucket_file(front.name, bucket), Routes::new([front.route(Some(&format!("/{bucket}"))).into()])?)));
    let opening = opening.collect::<Result<BTreeMap<_, _>, RouteError>>()?;
    let proxy = serving(target);
    let loaded = proxy.loaded().await?;
    let missing = opening.iter().filter(|(file, routes)| !loaded.serves(file, routes)).map(|(file, routes)| (file.as_str(), routes));
    proxy.install(missing, Ready::within().into()).await?;
    Ok(())
}

pub(super) async fn retire(target: ServiceTarget<'_>, front: &Name, buckets: &BTreeSet<&str>, fronts: &BTreeSet<&str>, published: &BTreeSet<&str>) -> Result<(), DeploymentError> {
    let proxy = serving(target);
    let loaded = proxy.loaded().await?;
    let is_retired = |file: &str| file.split_once('_').is_some_and(|(owner, bucket)| !fronts.contains(owner) || owner == front.as_ref() && !buckets.contains(bucket));
    close(&proxy, &loaded.files().filter(|file| !published.contains(file) && is_retired(file)).map(str::to_owned).collect()).await
}
