use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::app::process::{Http as HttpProbe, HttpPath, Probe, Ready, Stop};
use zirbana::names::Name;
use zirbana_docker::containers::files::Upload;
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::configuration::{Headers, LoadBalancer, Middleware, Router, Server, segment_rule};
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup};
use zirbana_reverse_proxy::traefik::{Administration, Proxy, Routes, configuration};

use super::containers::ServiceContainer;
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget};
use crate::DeploymentError;
use crate::ingress::ProxyContainer;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/etc/traefik/dynamic";

const BUCKETS: &str = "buckets";

const BUCKET: &str = "_bucket_";

pub(crate) const USER: (u32, u32) = (0, 0);

pub(crate) const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };

const PING_PORT: NonZero<u16> = NonZero::new(8081).unwrap();

const READY: Ready<NonZero<u16>> = Ready::Probe { probe: Probe::Http(HttpProbe { port: PING_PORT, path: HttpPath::from_static("/ping") }), .. };

pub(super) const RESERVED_PORTS: [NonZero<u16>; 2] = [ADMINISTRATION.port, PING_PORT];

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Traefik;

impl Service for Traefik {
    fn containers(&self, _: ContainerRequest<'_>) -> NEVec<ServiceContainer> {
        let ping = EntryPoint { name: "traefik-ping", port: PING_PORT.get(), .. };
        let startup = Startup { administration: ADMINISTRATION, routes: DIRECTORY, entry_points: &[], ping: Some(ping), resolver: None };
        NEVec::new(ServiceContainer { command: NEVec::from(("traefik".to_owned(), startup.arguments().collect())), port: PING_PORT, ready: READY, stop: Stop { .. }, .. })
    }

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { BTreeMap::from([(PING_PORT, READY)]) }

    async fn reconcile(
        &self,
        target: ServiceTarget<'_>,
        shares: ServiceShares<'_>,
        _: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<String>, Vec<DeploymentError>), DeploymentError> {
        let buckets = shares.overwritable.iter().map(|(front, bucket)| (front, bucket.as_str()));
        Ok((BTreeSet::new(), load_buckets(target, overwritable(buckets)).await.err().into_iter().collect()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn overwritable<'route>(buckets: impl IntoIterator<Item = (&'route Name, &'route str)>) -> Routes {
    let routers = buckets.into_iter().map(|(front, bucket)| bucket_route(front, bucket));
    Routes { routers: routers.collect(), ..Routes::default() }
}

fn bucket_route(front: &Name, bucket: &str) -> (String, Router) {
    let front = front.to_string();
    let router = Router { entry_points: BTreeSet::from([front.clone()]), rule: segment_rule(&format!("/{bucket}")), priority: 3, service: front.clone(), ..Router::default() };
    (format!("{front}{BUCKET}{bucket}"), router)
}

fn serving(target: ServiceTarget<'_>) -> Result<Proxy<ProxyContainer<'_>>, DeploymentError> {
    let host = ProxyContainer { docker: target.docker, container: target.container(None)? };
    Ok(Proxy { host, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() })
}

pub(super) async fn tighten_buckets<'route>(target: ServiceTarget<'_>, desired: &'route [(Name, String)]) -> Result<BTreeSet<&'route (Name, String)>, DeploymentError> {
    let proxy = serving(target)?;
    let (held, active) = (proxy.installed(BUCKETS).await?, proxy.loaded().await?);
    let recorded = held.filter(|held| active.has(held, |id, _| id.contains(BUCKET))).unwrap_or_default();
    let retained = desired.iter().filter_map(|entry| {
        let (name, route) = bucket_route(&entry.0, &entry.1);
        (recorded.routers.get(&name) == Some(&route)).then_some((entry, (name, route)))
    });
    let (retained, routers) = retained.unzip();
    load_buckets(target, Routes { routers, ..Routes::default() }).await?;
    Ok(retained)
}

async fn load_buckets(target: ServiceTarget<'_>, wanted: Routes) -> Result<(), DeploymentError> {
    serving(target)?.install(BUCKETS, &wanted, |id, _| id.contains(BUCKET), Ready::within().into()).await
}
