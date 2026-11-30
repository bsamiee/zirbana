use std::collections::BTreeMap;

use itertools::Itertools as _;
use serde::Serialize;
use zirbana_document::traefik::{FRONTS, USER};
use zirbana_document::{Name, Upload};
use zirbana_plan::Front;

use crate::SharesError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Serialize)]
struct Configuration<'name> {
    #[serde(skip_serializing_if = "Option::is_none")]
    http: Option<Http<'name>>,
}

#[derive(Serialize)]
struct Http<'name> {
    routers: BTreeMap<String, Router<'name>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    middlewares: BTreeMap<String, Middleware>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    services: BTreeMap<&'name str, Service>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Router<'name> {
    entry_points: [&'name str; 1],
    rule: String,
    priority: u8,
    service: &'name str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    middlewares: Vec<String>,
}

#[derive(Serialize)]
struct Middleware {
    headers: Headers,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Headers {
    custom_request_headers: BTreeMap<&'static str, &'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Service {
    load_balancer: LoadBalancer,
}

#[derive(Serialize)]
struct LoadBalancer {
    servers: [Server; 1],
}

#[derive(Serialize)]
struct Server {
    url: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn routers<'unlocked>(held: Option<&[u8]>, unlocked: impl IntoIterator<Item = (&'unlocked Name, &'unlocked str)>) -> Result<Option<Vec<u8>>, SharesError> {
    let exempted = unlocked.into_iter().map(|(front, spelling)| {
        let rule = format!("Path(`/{spelling}`) || PathPrefix(`/{spelling}/`)");
        (format!("{front}_bucket_{spelling}"), Router { entry_points: [front.as_ref()], rule, priority: 3, service: front.as_ref(), middlewares: Vec::new() })
    });
    let routers = exempted.collect::<BTreeMap<_, _>>();
    let http = (!routers.is_empty()).then_some(Http { routers, middlewares: BTreeMap::new(), services: BTreeMap::new() });
    let written = toml::to_string(&Configuration { http })?.into_bytes();
    Ok((held != Some(written.as_slice())).then_some(written))
}

pub fn fronted<'front>(fronts: impl IntoIterator<Item = &'front Front<'front>>) -> Result<(Vec<String>, Upload), SharesError> {
    let parts = fronts.into_iter().map(|Front { name, port }| {
        let (entry, writing) = (format!("--entryPoints.{name}"), format!("{name}_writes"));
        let flags = [format!("{entry}.address=:{port}"), format!("{entry}.http.sanitizePath=false"), format!("{entry}.transport.respondingTimeouts.readTimeout=0s")];
        let every = Router { entry_points: [name.as_ref()], rule: "PathPrefix(`/`)".to_owned(), priority: 1, service: name.as_ref(), middlewares: Vec::new() };
        let writes = Router { entry_points: [name.as_ref()], rule: "Method(`PUT`) || Method(`POST`)".to_owned(), priority: 2, service: name.as_ref(), middlewares: vec![writing.clone()] };
        let middleware = (writing.clone(), Middleware { headers: Headers { custom_request_headers: BTreeMap::from([("If-None-Match", "*")]) } });
        let service = (name.as_ref(), Service { load_balancer: LoadBalancer { servers: [Server { url: format!("http://{name}:{port}") }] } });
        (flags, [(name.to_string(), every), (writing, writes)], middleware, service)
    });
    let (flags, routers, middlewares, services): (Vec<_>, Vec<_>, _, _) = parts.multiunzip();
    let http = Http { routers: routers.into_iter().flatten().collect(), middlewares, services };
    let written = toml::to_string(&Configuration { http: Some(http) })?;
    Ok((flags.into_iter().flatten().collect(), Upload { path: FRONTS, uid: USER.0, gid: USER.1, bytes: written.into_bytes().into() }))
}
