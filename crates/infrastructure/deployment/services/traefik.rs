use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::process::{Probe, Ready};
use zirbana::names::Name;
use zirbana_docker::containers::files::Upload;
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::configuration::{Headers, LoadBalancer, Middleware, Router, Server, segment_rule};
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, Proxy, Routes, configuration};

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

pub(super) fn ready() -> (NonZero<u16>, Ready<NonZero<u16>>) { (ADMINISTRATION.port, Ready::Probe { probe: Probe::Exec(STARTUP.healthcheck()), .. }) }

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
        let create_only = Middleware { headers: Headers { custom_request_headers: BTreeMap::from([("If-None-Match".to_owned(), "*".to_owned())]) } };
        let load_balancer = LoadBalancer { servers: vec![Server { url: format!("http://{name}:{upstream}") }], servers_transport: None };
        (flags, [(name.to_string(), every), (writes.clone(), created)], (writes, create_only), (name.to_string(), configuration::Service { load_balancer }))
    });
    let (flags, routers, middlewares, services): (Vec<_>, Vec<_>, _, _) = parts.multiunzip();
    let http = Routes { routers: routers.into_iter().flatten().collect(), middlewares, services, ..Routes::default() };
    let (uid, gid) = USER;
    Ok((flags.into_iter().flatten().collect(), Upload { path: format!("{DIRECTORY}/fronts.toml"), uid, gid, bytes: http.render()?.into(), .. }))
}

// --- [BUCKETS]

fn bucket_route((front, bucket): &(Name, String)) -> (String, Router) { (format!("{front}_bucket_{bucket}"), router(front, 3, segment_rule(&format!("/{bucket}")))) }

fn serving(target: ServiceTarget<'_>) -> Proxy<ProxyContainer<'_>> {
    let host = ProxyContainer { docker: target.docker, container: target.container() };
    Proxy { host, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}

pub(super) async fn tighten_buckets<'route>(target: ServiceTarget<'_>, desired: &'route [(Name, String)]) -> Result<BTreeSet<&'route (Name, String)>, DeploymentError> {
    let proxy = serving(target);
    let (held, active) = tokio::join!(proxy.installed(BUCKETS), proxy.loaded());
    let (held, active) = (held?.unwrap_or_default(), active?);
    let is_retained = |entry: &&(Name, String)| {
        let (name, route) = bucket_route(entry);
        held.routers.get(&name) == Some(&route)
    };
    let retained = desired.iter().filter(is_retained).collect::<BTreeSet<_>>();
    if held.routers.len() != retained.len() || !active.serves(BUCKETS, &held) {
        load_buckets(target, retained.iter().copied()).await?;
    }
    Ok(retained)
}

pub(super) async fn load_buckets(target: ServiceTarget<'_>, buckets: impl IntoIterator<Item = &(Name, String)>) -> Result<(), DeploymentError> {
    let routes = Routes { routers: buckets.into_iter().map(bucket_route).collect(), ..Routes::default() };
    serving(target).install(BUCKETS, &routes, Ready::within().into()).await.map(drop)
}
