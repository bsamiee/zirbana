use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use backon::{ConstantBuilder, Retryable};
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::time::timeout;
use zirbana::app::process::{Http as HttpProbe, HttpPath, Probe, Ready, Stop};
use zirbana::names::Name;
use zirbana_docker::containers::files::Upload;
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::configuration::{Headers, Http, LoadBalancer, Middleware, Router, Server, segment_rule};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;
use zirbana_reverse_proxy::traefik::{Administration, configuration};

use super::containers::ServiceContainer;
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget};
use crate::DeploymentError;
use crate::containers::{read_file, write_file};
use crate::ingress::observed;

// --- [VALUES] --------------------------------------------------------------------------

const BUCKETS: &str = "/etc/traefik/dynamic/buckets.toml";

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
        let ping = [format!("--entryPoints.traefik-ping.address=:{PING_PORT}"), "--ping=true".to_owned(), "--ping.entryPoint=traefik-ping".to_owned()];
        let flags = ["--global.checkNewVersion=false", "--providers.file.directory=/etc/traefik/dynamic", "--providers.providersThrottleDuration=0s"].map(str::to_owned);
        NEVec::new(ServiceContainer {
            command: NEVec::from(("traefik".to_owned(), iter::chain(ADMINISTRATION.arguments(), ping).chain(flags).collect())),
            port: PING_PORT,
            ready: READY,
            stop: Stop { .. },
            ..
        })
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
        let (entry, writes) = (format!("--entryPoints.{name}"), format!("{name}_writes"));
        let flags = [format!("{entry}.address=:{listen}"), format!("{entry}.http.sanitizePath=false"), format!("{entry}.transport.respondingTimeouts.readTimeout=0s")];
        let listener = || Router { entry_points: BTreeSet::from([name.to_string()]), service: name.to_string(), ..Router::default() };
        let every = Router { rule: "PathPrefix(`/`)".to_owned(), priority: 1, ..listener() };
        let created = Router { rule: "Method(`PUT`) || Method(`POST`)".to_owned(), priority: 2, middlewares: vec![writes.clone()], ..listener() };
        let create_only = Middleware { headers: Headers { custom_request_headers: BTreeMap::from([("If-None-Match".to_owned(), "*".to_owned())]) } };
        let load_balancer = LoadBalancer { servers: vec![Server { url: format!("http://{name}:{upstream}") }], servers_transport: None };
        (flags, [(name.to_string(), every), (writes.clone(), created)], (writes, create_only), (name.to_string(), configuration::Service { load_balancer }))
    });
    let (flags, routers, middlewares, services): (Vec<_>, Vec<_>, _, _) = parts.multiunzip();
    let http = Http { routers: routers.into_iter().flatten().collect(), middlewares, services, ..Http::default() };
    let (uid, gid) = USER;
    Ok((flags.into_iter().flatten().collect(), Upload { path: "/etc/traefik/dynamic/fronts.toml".to_owned(), uid, gid, bytes: http.render()?.into(), .. }))
}

// --- [BUCKETS]

fn overwritable<'route>(buckets: impl IntoIterator<Item = (&'route Name, &'route str)>) -> Http {
    let routers = buckets.into_iter().map(|(front, bucket)| bucket_route(front, bucket));
    Http { routers: routers.collect(), ..Http::default() }
}

fn bucket_route(front: &Name, bucket: &str) -> (String, Router) {
    let front = front.to_string();
    let router = Router { entry_points: BTreeSet::from([front.clone()]), rule: segment_rule(&format!("/{bucket}")), priority: 3, service: front.clone(), ..Router::default() };
    (format!("{front}{BUCKET}{bucket}"), router)
}

fn is_loaded(held: &LoadedConfiguration, wanted: &Http) -> bool { held.has_routers(&wanted.routers, |id| id.contains(BUCKET)) }

pub(super) async fn tighten_buckets<'route>(target: ServiceTarget<'_>, desired: &'route [(Name, String)]) -> Result<BTreeSet<&'route (Name, String)>, DeploymentError> {
    let proxy = target.container(None)?;
    let previous = read_file(target.docker, &proxy, BUCKETS).await?;
    let active = observed(target.docker, &proxy).await?;
    let recorded = previous.as_deref().and_then(|file| Http::read(file).ok()).filter(|held| is_loaded(&active, held)).unwrap_or_default();
    let retained = desired.iter().filter_map(|entry| {
        let (name, route) = bucket_route(&entry.0, &entry.1);
        (recorded.routers.get(&name) == Some(&route)).then_some((entry, (name, route)))
    });
    let (retained, routers) = retained.unzip();
    update_buckets(target, &proxy, previous.as_deref(), &active, &Http { routers, ..Http::default() }).await?;
    Ok(retained)
}

async fn load_buckets(target: ServiceTarget<'_>, wanted: Http) -> Result<(), DeploymentError> {
    let proxy = target.container(None)?;
    let written = read_file(target.docker, &proxy, BUCKETS).await?;
    let active = observed(target.docker, &proxy).await?;
    update_buckets(target, &proxy, written.as_deref(), &active, &wanted).await
}

async fn update_buckets(target: ServiceTarget<'_>, proxy: &str, written: Option<&[u8]>, active: &LoadedConfiguration, wanted: &Http) -> Result<(), DeploymentError> {
    let rendered = wanted.render()?;
    let same = written.map_or(wanted.routers.is_empty(), |file| file == rendered.as_slice());
    if same && is_loaded(active, wanted) {
        return Ok(());
    }
    write_file(target.docker, proxy, BUCKETS, USER, &rendered).await?;
    let unloaded = || DeploymentError::from(io::Error::new(io::ErrorKind::TimedOut, format!("Traefik has yet to load the bucket routes on {proxy}")));
    let loading = async || is_loaded(&observed(target.docker, proxy).await?, wanted).ok_or_else(unloaded);
    let polling = loading.retry(ConstantBuilder::default().without_max_times());
    timeout(Duration::from(Ready::within()), polling).await.unwrap_or_else(|_| Err(unloaded()))
}
