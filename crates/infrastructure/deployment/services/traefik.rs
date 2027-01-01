use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::ContainerCreateBody;
use http::Method;
use itertools::Itertools;
use zirbana::names::Name;
use zirbana_certificates::Certificate;
use zirbana_docker::ContainerSpec;
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::health::{self, Check};
use zirbana_object_storage::PORT;
use zirbana_object_storage::servers::CREATE_ONLY;
use zirbana_registry::PinnedImage;
use zirbana_reverse_proxy::traefik::startup::{AliasHeaders, EntryPoint, Startup, Tls};
use zirbana_reverse_proxy::traefik::{Backend, CertificateName, Endpoint, Http, Revision, Route, RouteError, Routes};

use super::ServiceTarget;
use crate::DeploymentError;
use crate::network::ingress::{DIRECTORY, entry_point, front};
use crate::state::record::{MemberRecord, Record};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const STARTUP: Startup<'static> = Startup { directory: DIRECTORY, entry_points: &[], .. };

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
    pub(super) overwrites: Overwrites,
    pub(super) tls: Tls = Tls::Disabled,
}

impl<'front> Front<'front> {
    pub(super) fn new(stored: MemberRecord<'front>, overwrites: Overwrites) -> Result<Self, DeploymentError> { Ok(Self { name: stored.name, listen: stored.port(PORT)?, overwrites, .. }) }

    fn entry_point(self) -> EntryPoint<'front> {
        EntryPoint { name: self.name.as_ref(), port: self.listen.get(), tls: self.tls, alias_headers: AliasHeaders::Keep, sanitizes_path: false, read_timeout: None, .. }
    }

    fn route(self, http: Http) -> Route {
        let endpoint = Endpoint::Name { host: self.name.to_string(), port: PORT };
        let revisions = BTreeMap::from([(self.name.to_string(), Revision { backends: [Backend { endpoint, .. }].into(), .. })]);
        Route { entry_point: self.entry_point().into(), http: Some(http), revisions }
    }

    pub(super) fn bucket(self, bucket: &str) -> Result<Routes, RouteError> { Routes::new([self.route(Http { path: Some(format!("/{bucket}")), .. })]) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FRONTS]

impl Record {
    pub(crate) fn fronts(&self, machine: Option<&Name>, overwrites: Overwrites, includes: impl Fn(&Name) -> bool) -> Vec<Front<'_>> {
        self.proxied().filter(|server| includes(server.name)).filter_map(|server| Front::new(self.member(server.name, machine).ok()?, overwrites).ok()).collect()
    }
}

// --- [CONTAINERS]

pub(super) fn container(target: ServiceTarget<'_>, image: PinnedImage, fronts: &[Front<'_>], recorded: &[(&str, &Routes)], certificate: Option<&Certificate>) -> Result<ContainerSpec, RouteError> {
    const FRONTS: &str = "fronts";
    let fronts = fronts.iter().map(|front| Front { tls: certificate.map_or(front.tls, |_| Tls::Optional), ..*front }).collect::<Vec<_>>();
    let (header, value) = CREATE_ONLY;
    let create_only = |front: &Front<'_>| front.route(Http { methods: vec![Method::PUT, Method::POST], request_headers: BTreeMap::from([(header.to_owned(), Some(value.to_owned()))]), .. });
    let guarded = fronts.iter().filter(|front| matches!(front.overwrites, Overwrites::Refused)).map(create_only);
    let routes = Routes::new(fronts.iter().map(|front| front.route(Http { .. })).chain(guarded))?;
    let certificates = certificate.map(|certificate| (CertificateName::Default, certificate)).into_iter().collect::<Vec<_>>();
    let member = target.stored.member;
    let called = member.fronts.iter().map(|(process, &port)| (port, front(port), member.dialed.contains(process))).sorted().collect::<Vec<_>>();
    let entry_points = fronts.iter().map(|front| front.entry_point()).chain(called.iter().map(|(port, front, _)| entry_point(front, *port))).collect::<Vec<_>>();
    let startup = Startup { entry_points: &entry_points, routes: &[(FRONTS, &routes)], certificates: &certificates, ..STARTUP };
    let [uploads, initial] = [startup, Startup { routes: recorded, ..STARTUP }].map(|startup| {
        let files = startup.files().into_iter().map(|(path, bytes)| Upload { path, owner: FileOwner::Ids(0, 0), bytes, on_change: UploadChange::Replace, .. });
        files.collect::<Vec<_>>()
    });
    let dialed = called.iter().filter(|(.., is_dialed)| *is_dialed).map(|(port, ..)| *port);
    let ports = fronts.iter().map(|front| front.listen).chain(dialed).map(|port| (port, Some(port))).collect::<Vec<_>>();
    let stop_timeout = i64::try_from(startup.stop_timeout().as_secs()).ok();
    let body = ContainerCreateBody { cmd: Some(startup.command().into()), stop_timeout, ..ContainerCreateBody::default() };
    let probe = health::Probe { check: Some(Check::Command(startup.healthcheck())), .. };
    Ok(ContainerSpec { probe, uploads, initial, ..ContainerSpec::service(&target.docker.project, target.stored.name.as_ref(), image, &ports, body) })
}

// --- [BUCKETS]

pub(super) fn bucket_file(front: &Name, bucket: &str) -> String { format!("{front}_{bucket}") }
