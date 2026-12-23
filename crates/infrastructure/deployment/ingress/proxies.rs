use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::names::Name;
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::configuration::{Headers, Http, LoadBalancer, Middleware, Router, Server, Service, segment_rule};
use zirbana_reverse_proxy::traefik::runtime::LoadedConfiguration;

// --- [VALUES] --------------------------------------------------------------------------

const BUCKET: &str = "_bucket_";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn listeners<'front>(fronts: impl IntoIterator<Item = (&'front Name, NonZero<u16>, NonZero<u16>)>) -> Result<(Vec<String>, Vec<u8>), RouteError> {
    let parts = fronts.into_iter().map(|(name, listen, upstream)| {
        let (entry, writes) = (format!("--entryPoints.{name}"), format!("{name}_writes"));
        let flags = [format!("{entry}.address=:{listen}"), format!("{entry}.http.sanitizePath=false"), format!("{entry}.transport.respondingTimeouts.readTimeout=0s")];
        let listener = || Router { entry_points: BTreeSet::from([name.to_string()]), service: name.to_string(), ..Router::default() };
        let every = Router { rule: "PathPrefix(`/`)".to_owned(), priority: 1, ..listener() };
        let created = Router { rule: "Method(`PUT`) || Method(`POST`)".to_owned(), priority: 2, middlewares: vec![writes.clone()], ..listener() };
        let create_only = Middleware { headers: Headers { custom_request_headers: BTreeMap::from([("If-None-Match".to_owned(), "*".to_owned())]) } };
        let load_balancer = LoadBalancer { servers: vec![Server { url: format!("http://{name}:{upstream}") }], servers_transport: None };
        (flags, [(name.to_string(), every), (writes.clone(), created)], (writes, create_only), (name.to_string(), Service { load_balancer }))
    });
    let (flags, routers, middlewares, services): (Vec<_>, Vec<_>, _, _) = parts.multiunzip();
    let http = Http { routers: routers.into_iter().flatten().collect(), middlewares, services, ..Http::default() };
    Ok((flags.into_iter().flatten().collect(), http.render()?))
}

pub fn overwritable_buckets<'route>(buckets: impl IntoIterator<Item = (&'route Name, &'route str)>) -> Result<Http, RouteError> {
    let routers = buckets
        .into_iter()
        .map(|(front, bucket)| {
            let front = front.to_string();
            let router = Router { entry_points: BTreeSet::from([front.clone()]), rule: segment_rule(&format!("/{bucket}"))?, priority: 3, service: front.clone(), ..Router::default() };
            Ok((format!("{front}{BUCKET}{bucket}"), router))
        })
        .collect::<Result<_, RouteError>>()?;
    Ok(Http { routers, ..Http::default() })
}

#[must_use]
pub fn has_buckets(loaded: &LoadedConfiguration, wanted: &Http) -> bool { loaded.has_routers(&wanted.routers, |id| id.contains(BUCKET)) }
