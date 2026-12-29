use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::process::{Probe, Ready};
use zirbana::names::Name;
use zirbana_docker::containers::files::Upload;
use zirbana_reverse_proxy::traefik::configuration::{Middleware, Router, Routes, Server, segment_rule};
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, Proxy, RouteError, configuration};

use super::ServiceTarget;
use super::containers::ServiceContainer;
use crate::DeploymentError;
use crate::ingress::ProxyContainer;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/etc/traefik/dynamic";

const BUCKETS: &str = "buckets";

pub(crate) const USER: (u32, u32) = (0, 0);

pub(crate) const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };

const STARTUP: Startup<'static> = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &[], ping: None, resolver: None };

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn ready() -> (NonZero<u16>, Ready<NonZero<u16>>) { (ADMINISTRATION.port, Ready { probe: Probe::Exec(STARTUP.healthcheck()), .. }) }

pub(super) fn container() -> ServiceContainer {
    let (port, ready) = ready();
    ServiceContainer { command: NEVec::from(("traefik".to_owned(), STARTUP.arguments().collect())), port, ready, .. }
}

fn router(front: &Name, priority: usize, rule: String) -> Router { Router { entry_points: BTreeSet::from([front.to_string()]), rule, priority, service: front.to_string(), ..Router::default() } }

// --- [LISTENERS]

pub(super) fn listeners<'front>(fronts: impl IntoIterator<Item = (&'front Name, NonZero<u16>, NonZero<u16>)>) -> Result<(Vec<String>, Upload), RouteError> {
    let parts = fronts.into_iter().map(|(name, listen, upstream)| {
        let writes = format!("{name}_writes");
        let flags = EntryPoint { name: name.as_ref(), port: listen.get(), sanitizes_path: false, read_timeout: Some(Duration::ZERO) }.arguments();
        let every = router(name, 1, "PathPrefix(`/`)".to_owned());
        let created = Router { middlewares: vec![writes.clone()], ..router(name, 2, "Method(`PUT`) || Method(`POST`)".to_owned()) };
        let create_only = Middleware::Headers { custom_request_headers: BTreeMap::from([("If-None-Match".to_owned(), "*".to_owned())]) };
        let service = configuration::Service::LoadBalancer { servers: vec![Server { url: format!("http://{name}:{upstream}") }], servers_transport: None, health_check: None };
        (flags, [(name.to_string(), every), (writes.clone(), created)], (writes, create_only), (name.to_string(), service))
    });
    let (flags, routers, middlewares, services): (Vec<_>, Vec<_>, _, _) = parts.multiunzip();
    let http = Routes { routers: routers.into_iter().flatten().collect(), middlewares, services, ..Routes::default() };
    let (uid, gid) = USER;
    Ok((flags.into_iter().flatten().collect(), Upload { path: format!("{DIRECTORY}/fronts.yml"), uid, gid, bytes: http.render()?.into(), .. }))
}

// --- [BUCKETS]

fn serving(target: ServiceTarget<'_>) -> Proxy<ProxyContainer<'_>> {
    let host = ProxyContainer { docker: target.docker, container: target.container() };
    Proxy { host, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}

fn bucket(front: &Name, name: &str) -> Router { router(front, 3, segment_rule(&format!("/{name}"))) }

pub(super) async fn tighten_buckets<'front>(
    target: ServiceTarget<'_>,
    front: &Name,
    selected: &BTreeMap<&str, bool>,
    retires: bool,
    fronts: impl IntoIterator<Item = &'front Name>,
) -> Result<Routes, DeploymentError> {
    let proxy = serving(target);
    let (held, active) = tokio::join!(proxy.installed(BUCKETS), proxy.loaded());
    let (mut held, active) = (held?.unwrap_or_default(), active?);
    let present = retires.then(|| fronts.into_iter().map(AsRef::<str>::as_ref).collect::<BTreeSet<_>>());
    let prefix = format!("{front}_bucket_");
    let before = held.routers.len();
    held.routers.retain(|name, route| match name.strip_prefix(&prefix).filter(|_| route.service.as_str() == front.as_ref()) {
        Some(name) => match selected.get(name) {
            Some(&locked) => !locked && *route == bucket(front, name),
            None => !retires,
        },
        None => present.as_ref().is_none_or(|names| names.contains(route.service.as_str())),
    });
    if before != held.routers.len() || !active.serves(BUCKETS, &held) {
        proxy.install(BUCKETS, &held, Ready::within().into()).await?;
    }
    Ok(held)
}

pub(super) async fn load_buckets(target: ServiceTarget<'_>, mut held: Routes, front: &Name, selected: &BTreeMap<&str, bool>) -> Result<(), DeploymentError> {
    let before = held.routers.len();
    let unlocked = selected.iter().filter(|(_, locked)| !**locked);
    held.routers.extend(unlocked.map(|(name, _)| (format!("{front}_bucket_{name}"), bucket(front, name))));
    if before != held.routers.len() {
        serving(target).install(BUCKETS, &held, Ready::within().into()).await?;
    }
    Ok(())
}
