use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use http::uri::PathAndQuery;
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::process::{Http as HttpProbe, Probe, Ready};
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

const BUCKET: &str = "_bucket_";

pub(crate) const USER: (u32, u32) = (0, 0);

pub(crate) const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };

const PING_PORT: NonZero<u16> = NonZero::new(8081).unwrap();

pub(super) const READY: (NonZero<u16>, Ready<NonZero<u16>>) = (PING_PORT, Ready::Probe { probe: Probe::Http(HttpProbe { port: PING_PORT, path: PathAndQuery::from_static("/ping") }), .. });

pub(super) const RESERVED_PORTS: [NonZero<u16>; 2] = [ADMINISTRATION.port, PING_PORT];

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn container() -> ServiceContainer {
    let ping = EntryPoint { name: "traefik-ping", port: PING_PORT.get(), .. };
    let startup = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &[], ping: Some(ping), resolver: None };
    let (port, ready) = READY;
    ServiceContainer { command: NEVec::from(("traefik".to_owned(), startup.arguments().collect())), port, ready, .. }
}

// --- [LISTENERS]

pub(super) fn listeners<'front>(fronts: impl IntoIterator<Item = (&'front Name, NonZero<u16>, NonZero<u16>)>) -> Result<(Vec<String>, Upload), RouteError> {
    let parts = fronts.into_iter().map(|(name, listen, upstream)| {
        let writes = format!("{name}_writes");
        let flags = EntryPoint { name: name.as_ref(), port: listen.get(), sanitizes_path: false, read_timeout: Some(Duration::ZERO) }.arguments();
        let listener = || Router { entry_points: BTreeSet::from([name.to_string()]), service: name.to_string(), ..Router::default() };
        let every = Router { rule: "PathPrefix(`/`)".to_owned(), priority: 1, ..listener() };
        let created = Router { rule: "Method(`PUT`) || Method(`POST`)".to_owned(), priority: 2, middlewares: vec![writes.clone()], ..listener() };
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

fn bucket_route((front, bucket): &(Name, String)) -> (String, Router) {
    let front = front.to_string();
    let router = Router { entry_points: BTreeSet::from([front.clone()]), rule: segment_rule(&format!("/{bucket}")), priority: 3, service: front.clone(), ..Router::default() };
    (format!("{front}{BUCKET}{bucket}"), router)
}

fn serving(target: ServiceTarget<'_>) -> Proxy<ProxyContainer<'_>> {
    let host = ProxyContainer { docker: target.docker, container: target.container() };
    Proxy { host, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() }
}

fn bucket_routes<'route>(buckets: impl IntoIterator<Item = &'route (Name, String)>) -> Routes { Routes { routers: buckets.into_iter().map(bucket_route).collect(), ..Routes::default() } }

pub(super) async fn tighten_buckets<'route>(target: ServiceTarget<'_>, desired: &'route [(Name, String)]) -> Result<BTreeSet<&'route (Name, String)>, DeploymentError> {
    let proxy = serving(target);
    let (held, active) = tokio::join!(proxy.installed(BUCKETS), proxy.loaded());
    let (held, active) = (held?.unwrap_or_default(), active?);
    let is_served = active.serves(BUCKETS, &held);
    let is_retained = |entry: &&(Name, String)| {
        let (name, route) = bucket_route(entry);
        is_served && held.routers.get(&name) == Some(&route)
    };
    let retained = desired.iter().filter(is_retained).collect::<BTreeSet<_>>();
    if !is_served || held != bucket_routes(retained.iter().copied()) {
        load_buckets(target, retained.iter().copied()).await?;
    }
    Ok(retained)
}

pub(super) async fn load_buckets(target: ServiceTarget<'_>, buckets: impl IntoIterator<Item = &(Name, String)>) -> Result<(), DeploymentError> {
    serving(target).install(BUCKETS, &bucket_routes(buckets), Ready::within().into()).await.map(drop)
}
