use std::collections::BTreeMap;

use serde::Serialize;
use zirbana_document::traefik::FRONTS;
use zirbana_document::{Name, Upload};

use crate::PlanError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct Front<'front> {
    pub(crate) name: &'front Name,
    pub(crate) port: core::num::NonZero<u16>,
}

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

pub fn routers<'unlocked>(held: Option<&[u8]>, unlocked: impl IntoIterator<Item = (&'unlocked Name, &'unlocked str)>) -> Result<Option<Vec<u8>>, PlanError> {
    let exempted = unlocked.into_iter().map(|(front, spelling)| {
        let rule = format!("Path(`/{spelling}`) || PathPrefix(`/{spelling}/`)");
        (format!("{front}_bucket_{spelling}"), Router { entry_points: [front.as_ref()], rule, priority: 3, service: front.as_ref(), middlewares: Vec::new() })
    });
    let routers = exempted.collect::<BTreeMap<_, _>>();
    let http = (!routers.is_empty()).then_some(Http { routers, middlewares: BTreeMap::new(), services: BTreeMap::new() });
    let written = toml::to_string(&Configuration { http })?.into_bytes();
    Ok((held != Some(written.as_slice())).then_some(written))
}

pub(crate) fn fronted<'front>(fronts: impl IntoIterator<Item = &'front Front<'front>> + Clone) -> Result<(Vec<String>, Upload), PlanError> {
    let flags = fronts.clone().into_iter().flat_map(|Front { name, port }| {
        let entry = format!("--entryPoints.{name}");
        [format!("{entry}.address=:{port}"), format!("{entry}.http.sanitizePath=false"), format!("{entry}.transport.respondingTimeouts.readTimeout=0s")]
    });
    let routers = fronts.clone().into_iter().flat_map(|Front { name, port: _ }| {
        let every = Router { entry_points: [name.as_ref()], rule: "PathPrefix(`/`)".to_owned(), priority: 1, service: name.as_ref(), middlewares: Vec::new() };
        let writes = Router { entry_points: [name.as_ref()], rule: "Method(`PUT`) || Method(`POST`)".to_owned(), priority: 2, service: name.as_ref(), middlewares: vec![format!("{name}_writes")] };
        [(name.to_string(), every), (format!("{name}_writes"), writes)]
    });
    let middlewares =
        fronts.clone().into_iter().map(|Front { name, port: _ }| (format!("{name}_writes"), Middleware { headers: Headers { custom_request_headers: BTreeMap::from([("If-None-Match", "*")]) } }));
    let services = fronts.into_iter().map(|Front { name, port }| (name.as_ref(), Service { load_balancer: LoadBalancer { servers: [Server { url: format!("http://{name}:{port}") }] } }));
    let http = Http { routers: routers.collect(), middlewares: middlewares.collect(), services: services.collect() };
    let written = toml::to_string(&Configuration { http: Some(http) })?;
    Ok((flags.collect(), Upload { path: FRONTS, uid: 0, gid: 0, bytes: written.into_bytes().into() }))
}
