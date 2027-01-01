use core::{assert_matches, cell::RefCell, error::Error, iter, mem, net::SocketAddr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use http::{Method, StatusCode};
use jiff::SignedDuration;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretSlice};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use zirbana_faults::{Failpoint, Fault, block_on_paused, sweep};
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Startup, Tls};
use zirbana_reverse_proxy::traefik::{
    Backend, Check, Endpoint, Expected, Failure, HealthRequest, Host, Http, Probe, Protocol, Proxies, Proxy, Revision, Route, RouteError, RouteState, Routes, SwitchError,
};

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/routes";
const FILE: &str = "orders";
const HOST: &str = "orders.example.com";

const WITHIN: Duration = Duration::from_secs(10);
const INTERVAL: Duration = Duration::from_secs(5);
const TIMEOUT: Duration = Duration::from_secs(2);

const PRIVATE: EntryPoint<'static> = EntryPoint { name: "private", port: 8081, .. };
const PUBLIC: EntryPoint<'static> = EntryPoint { name: "public", port: 80, .. };
const TLS: EntryPoint<'static> = EntryPoint { name: "tls", port: 443, tls: Tls::Terminated, .. };
const EDGE: EntryPoint<'static> = EntryPoint { name: "edge", port: 8082, .. };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Traefik {
    files: BTreeMap<String, Value>,
    entry_points: BTreeSet<&'static str>,
    down: BTreeSet<SocketAddr>,
    refused: BTreeSet<HealthRequest>,
    asked: BTreeSet<String>,
    invalid: BTreeSet<SocketAddr>,
    routed: Vec<BTreeSet<String>>,
}

impl Traefik {
    fn entries(&self, layer: &str, section: &str) -> impl Iterator<Item = (&String, &Value)> { self.files.values().filter_map(move |file| file.get(layer)?.get(section)?.as_object()).flatten() }

    fn report(&self) -> Value {
        let http = [("http", "routers", "routers"), ("http", "middlewares", "middlewares"), ("http", "services", "services")];
        let sections = http.into_iter().chain([("tcp", "routers", "tcpRouters"), ("tcp", "services", "tcpServices")]);
        let reported = sections.map(|(layer, section, key)| (key, self.entries(layer, section).map(|(name, entry)| (format!("{name}@file"), self.with_status(layer, entry))).collect::<Value>()));
        reported.chain([("udpServices", self.files.values().flat_map(marked).collect())]).collect()
    }

    fn with_status(&self, layer: &str, entry: &Value) -> Value {
        let texts = |key: &str| entry.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        let absent = texts("entryPoints").filter(|name| !self.entry_points.contains(name)).map(|name| format!("entryPoint {name:?} doesn't exist"));
        let invalid = servers(entry).filter(|server| is_among(server, &self.invalid)).map(|server| format!("error parsing server {server}"));
        let children = entry.pointer("/weighted/services").and_then(Value::as_array).filter(|_| states(entry, "/weighted/healthCheck")).into_iter().flatten();
        let unprobed =
            children.filter_map(|child| child.get("name")?.as_str()).filter(|child| !self.passes_health(layer, child)).map(|child| format!("child service {child} not a healthcheck.StatusUpdater"));
        let errors = absent.chain(invalid).chain(unprobed).collect::<Vec<_>>();
        let status = servers(entry).map(|server| (server, if is_among(server, &self.down) { "DOWN" } else { "UP" })).collect::<Value>();
        let state = [("serverStatus".to_owned(), status), ("error".to_owned(), errors.into())];
        entry.as_object().cloned().into_iter().flatten().chain(state).collect()
    }

    fn passes_health(&self, layer: &str, service: &str) -> bool {
        let found = self.entries(layer, "services").find(|(name, _)| *name == service.trim_end_matches("@file"));
        found.is_some_and(|(_, service)| ["/loadBalancer/healthCheck", "/weighted/healthCheck"].iter().any(|health| states(service, health)))
    }

    fn shares(&self, entry_point: EntryPoint<'_>) -> BTreeMap<String, f64> {
        let layers = ["http", "tcp"].into_iter();
        let routers = layers.flat_map(|layer| self.entries(layer, "routers").map(move |(_, router)| (layer, router)));
        let entered = routers.filter(|(_, router)| router.get("entryPoints").and_then(Value::as_array).is_some_and(|names| names.contains(&entry_point.name.into())));
        entered.filter_map(|(layer, router)| Some(self.split(layer, router.get("service")?.as_str()?, 1.0))).flatten().collect()
    }

    fn split(&self, layer: &str, service: &str, share: f64) -> Vec<(String, f64)> {
        let Some((_, service)) = self.entries(layer, "services").find(|(name, _)| *name == service.trim_end_matches("@file")) else { return Vec::new() };
        let weight = |child: &Value| child.get("weight").and_then(Value::as_f64).unwrap_or_default();
        match service.pointer("/weighted/services").and_then(Value::as_array) {
            Some(children) => {
                let total = children.iter().map(weight).sum::<f64>();
                children.iter().filter_map(|child| Some(self.split(layer, child.get("name")?.as_str()?, share * weight(child) / total))).flatten().collect()
            }
            None => {
                let each = servers(service).map(|_| 1.0).sum::<f64>();
                servers(service).map(|server| (server.rsplit('/').next().unwrap_or(server).to_owned(), (share / each * 1.0e4).round() / 1.0e4)).collect()
            }
        }
    }
}

#[derive(Debug)]
struct Connected {
    traefik: Arc<Mutex<Traefik>>,
    point: Arc<Failpoint>,
}

impl Connected {
    async fn call<T: Send>(&self, effect: impl FnOnce(&mut Traefik) -> T + Send) -> Result<T, RouteError> {
        self.point.call(async { Ok(effect(&mut self.traefik.lock())) }, || RouteError::Host(io::Error::from(io::ErrorKind::NotConnected))).await
    }
}

#[async_trait]
impl Host for Connected {
    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { self.call(|traefik| traefik.files.get(path).map(|file| file.to_string().into_bytes())).await }

    async fn write(&self, files: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError> {
        let decoded = files.iter().map(|(path, contents)| Ok((path.clone(), contents.as_ref().map(document).transpose()?))).collect::<Result<Vec<_>, RouteError>>()?;
        let replace = |traefik: &mut Traefik| {
            for (path, contents) in decoded {
                match contents {
                    Some(contents) => drop(traefik.files.insert(path, contents)),
                    None => drop(traefik.files.remove(&path)),
                }
                let routed = traefik.entries("http", "routers").map(|(name, _)| name.clone()).collect();
                traefik.routed.push(routed);
            }
        };
        self.call(replace).await
    }

    async fn restart_with(&self, files: &BTreeMap<String, SecretSlice<u8>>) -> Result<(), RouteError> {
        self.write(&files.iter().map(|(path, contents)| (path.clone(), Some(contents.clone()))).collect()).await
    }

    async fn get(&self, _: &[String]) -> Result<Vec<u8>, RouteError> {
        let listings = |traefik: &mut Traefik| [traefik.report(), traefik.entry_points.iter().map(|name| json!({ "name": name, "address": ":0" })).collect(), json!([])];
        Ok(self.call(listings).await?.map(|listing| listing.to_string()).concat().into_bytes())
    }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> {
        let answer = |traefik: &mut Traefik| {
            traefik.asked.extend(requests.iter().map(|request| request.endpoint.to_string()));
            let is_up = |request: &HealthRequest| !is_among(&request.endpoint.to_string(), &traefik.down) && !traefik.refused.contains(request);
            requests.iter().map(|request| Ok(if is_up(request) { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE })).collect()
        };
        self.call(answer).await
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(Vec::new()) }
}

struct Entrances {
    traefiks: BTreeMap<String, Arc<Mutex<Traefik>>>,
    states: RefCell<BTreeMap<String, RouteState<String>>>,
}

impl Entrances {
    fn new<const COUNT: usize>(names: [&str; COUNT]) -> Self {
        let traefik = || Traefik { entry_points: [PRIVATE, PUBLIC, TLS, EDGE].map(|entry_point| entry_point.name).into(), ..Traefik::default() };
        Self { traefiks: names.map(|name| (name.to_owned(), Arc::new(Mutex::new(traefik())))).into(), states: RefCell::default() }
    }

    fn proxies(&self, point: &Arc<Failpoint>) -> Proxies<'static, String, Connected> {
        let proxy = |traefik: &Arc<Mutex<Traefik>>| {
            let host = Connected { traefik: Arc::clone(traefik), point: Arc::clone(point) };
            Proxy { host, directory: DIRECTORY.to_owned(), .. }
        };
        Proxies { members: self.traefiks.iter().map(|(name, traefik)| (name.clone(), proxy(traefik))).collect(), loads_within: WITHIN, interchangeable: &[PUBLIC.name, TLS.name, EDGE.name], .. }
    }

    fn change(&self, change: impl Fn(&mut Traefik)) { self.traefiks.values().for_each(|traefik| change(&mut traefik.lock())); }
    fn shares(&self, entry_point: EntryPoint<'_>) -> Vec<BTreeMap<String, f64>> { self.traefiks.values().map(|traefik| traefik.lock().shares(entry_point)).collect() }

    fn unrecorded(&self) -> serde_json::Result<BTreeSet<(String, String)>> {
        let states = self.states.borrow();
        let covered = self.traefiks.iter().map(|(name, traefik)| {
            let recorded = states.values().flat_map(|state| [&state.serving, &state.next]).filter_map(|side| side.get(name)).map(serde_json::to_string).collect::<Result<String, _>>()?;
            Ok((name, traefik.lock().shares(PUBLIC).into_keys().filter(|backend| !recorded.contains(backend)).collect::<Vec<_>>()))
        });
        let uncovered = covered.collect::<serde_json::Result<Vec<_>>>()?;
        Ok(uncovered.into_iter().flat_map(|(name, backends)| backends.into_iter().map(|backend| (name.clone(), backend))).collect())
    }

    async fn save(&self, states: &BTreeMap<String, RouteState<String>>, point: &Failpoint) -> io::Result<()> {
        let saving = async {
            let stored = serde_path_to_error::deserialize::<_, BTreeMap<_, _>>(serde_json::to_value(states)?).map_err(io::Error::other)?;
            self.states.borrow_mut().extend(stored);
            assert_eq!(self.unrecorded()?, BTreeSet::new(), "visitors reach backends that their owner may stop by {states:?}");
            Ok(())
        };
        point.call(saving, || io::Error::other("the store gave no answer")).await
    }

    async fn switch(&self, routes: impl IntoIterator<Item = Route>, point: &Arc<Failpoint>) -> Result<BTreeMap<String, RouteState<String>>, SwitchError<String>> {
        let routes = Routes::new(routes).map_err(|refused| SwitchError::Refused(Failure::Proxies(BTreeMap::from([(FILE.to_owned(), refused)]))))?;
        let earlier = self.states.borrow().clone();
        self.proxies(point).switch(|_| BTreeMap::from([(FILE.to_owned(), routes.clone())]), &earlier, async |states| self.save(states, point).await).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(contents: &SecretSlice<u8>) -> Result<Value, RouteError> {
    let quoted = contents.expose_secret().split(|byte| *byte == b'`').nth(1).unwrap_or_default();
    Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(quoted))?)
}

fn marked(document: &Value) -> impl Iterator<Item = (String, Value)> {
    let digest = hex::encode(Sha256::digest(document.to_string().replace('`', r"\u0060")));
    let services = document.pointer("/udp/services").and_then(Value::as_object).into_iter().flatten();
    services.map(move |(name, service)| {
        let marker = service.pointer("/loadBalancer/servers/0").cloned().unwrap_or_default();
        (format!("{name}@file"), json!({ "loadBalancer": { "servers": [marker, { "address": digest }] } }))
    })
}

fn servers(service: &Value) -> impl Iterator<Item = &str> {
    let servers = service.pointer("/loadBalancer/servers").and_then(Value::as_array).into_iter().flatten();
    servers.filter_map(|server| server.get("url").or_else(|| server.get("address"))?.as_str())
}

fn states(entry: &Value, pointer: &str) -> bool { entry.pointer(pointer).is_some_and(|stated| !stated.is_null()) }
fn is_among(server: &str, backends: &BTreeSet<SocketAddr>) -> bool { backends.iter().any(|backend| server.ends_with(&backend.to_string())) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn backend(number: u8) -> SocketAddr { ([192, 0, 2, number], 8080).into() }

fn probed(backend: SocketAddr, path: &str) -> Backend {
    let check = Check::Http { path: path.to_owned(), expected: Expected::Success };
    Backend { endpoint: backend.into(), probe: Some(Probe { check, interval: INTERVAL, timeout: TIMEOUT }), .. }
}

fn led(host: &str, revision: &str, backends: impl IntoIterator<Item = SocketAddr>) -> Route {
    let backends = backends.into_iter().map(|backend| probed(backend, "/ready")).collect();
    Route { entry_point: PUBLIC.into(), http: Some(Http { host: Some(host.to_owned()), .. }), revisions: BTreeMap::from([(revision.to_owned(), Revision { backends, .. })]) }
}

fn orders(revision: &str, backends: impl IntoIterator<Item = SocketAddr>) -> Route { led(HOST, revision, backends) }

fn all_to(backend: SocketAddr) -> BTreeMap<String, f64> { BTreeMap::from([(backend.to_string(), 1.0)]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TRANSITIONS]

#[rstest]
#[case::to_a_later_file("api", "web")]
#[case::to_an_earlier_file("web", "api")]
#[tokio::test]
async fn a_route_that_moves_between_two_files_has_one_of_them_after_every_write(#[case] former: &str, #[case] next: &str) -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["edge"]), Failpoint::off());
    let kept = || led("kept.example.com", "v1", [backend(1)]);
    let moving = |revision, number| orders(revision, [backend(number)]);
    let [both, stayed, moved] = [Routes::new([kept(), moving("v1", 2)])?, Routes::new([kept()])?, Routes::new([moving("v2", 3)])?];
    let gaps = || {
        let written = entrances.traefiks.values().flat_map(|traefik| mem::take(&mut traefik.lock().routed));
        written.filter(|routers| !routers.iter().any(|router| router.contains(HOST))).collect::<Vec<_>>()
    };
    let proxies = entrances.proxies(&point);
    let first = proxies.switch(|_| BTreeMap::from([(former.to_owned(), both.clone())]), &BTreeMap::new(), async |_| Ok(())).await?;
    assert_eq!(gaps(), Vec::<BTreeSet<String>>::new(), "first routes");
    let parted = |_: &String| BTreeMap::from([(former.to_owned(), stayed.clone()), (next.to_owned(), moved.clone())]);
    let second = proxies.switch(parted, &first, async |_| Ok(())).await?;
    assert_eq!(gaps(), Vec::<BTreeSet<String>>::new(), "from {former} to {next}");
    proxies.restore(&second, async |_| Ok(())).await?;
    assert_eq!(gaps(), Vec::<BTreeSet<String>>::new(), "back to {former}");
    Ok(())
}

#[rstest]
fn all_proxies_serve_the_next_routes_or_all_the_former_ones_whichever_call_fails(
    #[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault,
) -> Result<(), Box<dyn Error>> {
    let [first, second, third] = [1, 2, 3].map(backend);
    let swept = sweep(fault, 1, async |point| -> Result<(), Box<dyn Error>> {
        let (entrances, whole) = (Entrances::new(["east", "north", "west"]), Failpoint::off());
        entrances.switch([orders("v1", [first])], &whole).await?;
        let outcome = point.run(entrances.switch([orders("v2", [second])], point)).await;
        assert_eq!(entrances.unrecorded()?, BTreeSet::new(), "{point}, and the owner of the backends reads the store");
        match outcome {
            Some(Ok(_) | Err(SwitchError::Unsaved(_))) => assert_eq!(entrances.shares(PUBLIC), vec![all_to(second); 3], "{point}"),
            Some(Err(SwitchError::Refused(_) | SwitchError::Returned { .. })) => assert_eq!(entrances.shares(PUBLIC), vec![all_to(first); 3], "{point}"),
            Some(Err(SwitchError::Unrestored { .. })) | None => {}
        }
        let states = entrances.switch([orders("v3", [third])], &whole).await?;
        assert_eq!(entrances.shares(PUBLIC), vec![all_to(third); 3], "{point}, then the next release");
        entrances.proxies(&whole).restore(&states, async |states| entrances.save(states, &whole).await).await?;
        let returned = entrances.shares(PUBLIC);
        assert!([first, second].map(|former| vec![all_to(former); 3]).contains(&returned), "{point}, then taken back to {returned:?}");
        Ok(())
    });
    block_on_paused(swept)??;
    Ok(())
}

#[rstest]
#[case::before_it_got_its_files(2)]
#[case::after_it_got_its_files(3)]
fn a_proxy_whose_host_went_away_is_given_up_long_before_the_time_it_has_to_load(#[case] call: usize) -> Result<(), Box<dyn Error>> {
    const LOADS_WITHIN: Duration = Duration::from_mins(1);
    let switching = async {
        let (entrances, whole, gone) = (Entrances::new(["web"]), Failpoint::off(), Fault::Unreachable.at(call));
        let recorded = entrances.switch([orders("v1", [backend(1)])], &whole).await?;
        let (proxies, started) = (Proxies { loads_within: LOADS_WITHIN, ..entrances.proxies(&gone) }, Instant::now());
        let next = Routes::new([orders("v2", [backend(2)])])?;
        let ended = proxies.switch(|_| BTreeMap::from([(FILE.to_owned(), next.clone())]), &recorded, async |states| entrances.save(states, &whole).await).await;
        assert_matches!(ended, Err(SwitchError::Unrestored { failure: Some(_), .. }), "nobody knows what it serves");
        assert!(started.elapsed() < LOADS_WITHIN / 2, "it was waited for during {:?}", started.elapsed());
        Ok::<_, Box<dyn Error>>(())
    };
    block_on_paused(switching)?
}

#[tokio::test]
async fn a_failed_switch_returns_to_the_recorded_routes_and_not_to_a_file_somebody_left() -> Result<(), Box<dyn Error>> {
    let [current, left, next] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let recorded = entrances.switch([orders("v1", [current])], &point).await?;
    entrances.change(|traefik| {
        traefik.invalid.insert(next);
        traefik.files.values_mut().for_each(|file| *file = file.to_string().replace(&current.to_string(), &left.to_string()).parse().unwrap_or_default());
    });
    assert_eq!(entrances.shares(PUBLIC), [all_to(left)], "the file no longer holds what is recorded");
    let release = Routes::new([orders("v2", [next])])?;
    let failed = entrances.proxies(&point).switch(|_| BTreeMap::from([(FILE.to_owned(), release.clone())]), &recorded, async |_| Ok(())).await;
    assert_matches!(failed, Err(SwitchError::Returned { unsaved: None, .. }), "Traefik refuses {next}");
    assert_eq!(entrances.shares(PUBLIC), [all_to(current)]);
    Ok(())
}

#[tokio::test]
async fn a_proxy_that_is_left_out_stays_in_the_state_until_it_is_taken_out() -> Result<(), Box<dyn Error>> {
    let [first, second, third] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let release = |revision, backend| Ok::<_, RouteError>(BTreeMap::from([(FILE.to_owned(), Routes::new([orders(revision, [backend])])?)]));
    let [v1, v2, v3] = [release("v1", first)?, release("v2", second)?, release("v3", third)?];
    let east = || {
        let proxies = entrances.proxies(&point);
        Proxies { members: proxies.members.into_iter().filter(|(name, _)| name == "east").collect(), ..proxies }
    };
    let save = async |states: &BTreeMap<String, RouteState<String>>| entrances.save(states, &point).await;
    let both = entrances.proxies(&point).switch(|_| v1.clone(), &BTreeMap::new(), &save).await?;
    let one = east().switch(|_| v2.clone(), &both, &save).await?;
    assert_eq!(entrances.shares(PUBLIC), [all_to(second), all_to(first)], "west still leads to {first}, and the state says so");

    let unanswered = async |states: &BTreeMap<String, RouteState<String>>| entrances.save(states, &point).await.and(Err(io::Error::other("the store took it and gave no answer")));
    let refused = entrances.proxies(&point).switch(|_| v3.clone(), &one, unanswered).await;
    assert_matches!(refused, Err(SwitchError::Refused(Failure::Storage(_))));
    let interrupted = entrances.states.borrow().clone();
    let unknown = east().switch(|_| v3.clone(), &interrupted, &save).await;
    let Err(SwitchError::Unrestored { failure: None, restoring: Failure::Proxies(failures) }) = unknown else { return Err(format!("nobody knows what west serves: {unknown:?}").into()) };
    assert_matches!(failures.iter().collect::<Vec<_>>()[..], [(name, RouteError::LeftOut)] if name == "west");
    assert_eq!(entrances.shares(PUBLIC), [all_to(second), all_to(first)], "nothing was touched");

    let withdrawn = interrupted.into_iter().map(|(file, state)| (file, state.filter(|name| name != "west"))).collect();
    let alone = east().switch(|_| v3.clone(), &withdrawn, async |_| Ok(())).await?;
    assert_eq!(alone.values().flat_map(|state| state.serving.keys()).collect::<Vec<_>>(), ["east"]);
    assert_eq!(entrances.shares(PUBLIC), [all_to(third), all_to(first)]);
    Ok(())
}

#[tokio::test]
async fn a_first_switch_can_return_to_routes_that_only_a_file_holds() -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let request_headers = BTreeMap::from([("X-Shop".to_owned(), Some("orders".to_owned())), ("X-Debug".to_owned(), None)]);
    let http = Http { host: Some(HOST.to_owned()), path: Some("/api".to_owned()), methods: vec![Method::GET], request_headers, response_timeout: Some(TIMEOUT) };
    let former = Routes::new([Route { http: Some(http), ..orders("v1", [backend(1)]) }])?;
    let files = Startup { directory: DIRECTORY, entry_points: &[PUBLIC], routes: &[(FILE, &former)], .. }.files();
    let files = files.iter().map(|(path, contents)| Ok((path.clone(), document(contents)?))).collect::<Result<BTreeMap<_, _>, RouteError>>()?;
    entrances.change(|traefik| traefik.files.extend(files.clone()));

    let switched = entrances.switch([orders("v2", [backend(2)])], &point).await?;
    let previous = switched.get(FILE).and_then(|state| state.former.get("web"));
    assert_eq!((previous, entrances.shares(PUBLIC)), (Some(&former), vec![all_to(backend(2))]));
    entrances.proxies(&point).restore(&switched, async |_| Ok(())).await?;
    assert_eq!(entrances.shares(PUBLIC), [all_to(backend(1))]);
    Ok(())
}

#[tokio::test]
async fn a_file_whose_routes_nobody_can_read_leaves_the_proxy() -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    entrances.switch([orders("v1", [backend(1)])], &point).await?;
    entrances.change(|traefik| {
        let markers = traefik.files.values_mut().filter_map(|file| file.pointer_mut(&format!("/udp/services/{FILE}/loadBalancer/servers/0/address")));
        markers.for_each(|marker| *marker = r#"{"routes":{"former":{}}}"#.into());
    });
    let proxies = entrances.proxies(&point);
    let proxy = proxies.members.get("web").ok_or("the entrance has a proxy")?;
    assert_eq!(proxy.loaded().await?.files().collect::<Vec<_>>(), [FILE]);
    proxy.install(&proxy.loaded().await?, [(FILE, &Routes::default())], WITHIN).await?;
    assert_eq!(entrances.shares(PUBLIC), [BTreeMap::new()]);
    Ok(())
}

#[tokio::test]
async fn a_rule_that_somebody_changed_in_a_file_comes_back_with_the_next_switch_to_the_same_routes() -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let release = || [orders("v1", [backend(1)])];
    let documents = || entrances.traefiks.values().map(|traefik| traefik.lock().files.clone()).collect::<Vec<_>>();
    entrances.switch(release(), &point).await?;
    let written = documents();
    entrances.change(|traefik| {
        let routers = traefik.files.values_mut().filter_map(|file| file.pointer_mut("/http/routers")?.as_object_mut()).flatten();
        routers.for_each(|(_, router)| *router = json!({ "entryPoints": ["public"], "rule": "PathPrefix(`/`)" }));
    });
    assert_ne!(documents(), written, "its marker is as before");
    entrances.switch(release(), &point).await?;
    assert_eq!(documents(), written);
    Ok(())
}

#[tokio::test]
async fn a_switch_to_the_routes_that_serve_costs_one_request_to_each_proxy_that_nobody_has_read_yet() -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let (release, first) = (Routes::new([orders("v1", [backend(1)])])?, entrances.switch([orders("v1", [backend(1)])], &point).await?);
    let (loaded, _) = entrances.proxies(&point).each(async |_, proxy| proxy.loaded().await).await;
    for (proxies, requests) in [(entrances.proxies(&point), 2), (Proxies { loaded, ..entrances.proxies(&point) }, 0)] {
        let before = point.calls();
        let again = proxies.switch(|_| BTreeMap::from([(FILE.to_owned(), release.clone())]), &first, async |states| entrances.save(states, &point).await).await?;
        assert_eq!((&again, point.calls() - before), (&first, requests), "no backend is asked and nothing is written or saved");
    }
    Ok(())
}

#[tokio::test]
async fn a_backend_moves_between_proxies_of_its_own_files_in_one_step() -> Result<(), Box<dyn Error>> {
    let [current, next] = [1, 2].map(backend);
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let step = |revision: &str, backend: SocketAddr, caller: &'static str| {
        let revisions = BTreeMap::from([(revision.to_owned(), Revision { backends: [Backend { endpoint: backend.into(), .. }].into(), .. })]);
        let calls = Routes::new([Route { entry_point: PRIVATE.into(), http: None, revisions }])?;
        let visits = Routes::new([orders(revision, [backend])])?;
        Ok::<_, RouteError>(move |proxy: &String| {
            let called = (proxy == caller).then(|| ("calls".to_owned(), calls.clone()));
            iter::once((FILE.to_owned(), visits.clone())).chain(called).collect::<BTreeMap<_, _>>()
        })
    };
    let save = async |states: &BTreeMap<String, RouteState<String>>| entrances.save(states, &point).await;
    let first = entrances.proxies(&point).switch(step("v1", current, "east")?, &BTreeMap::new(), &save).await?;
    assert_eq!(entrances.shares(PRIVATE), [all_to(current), BTreeMap::new()]);
    entrances.proxies(&point).switch(step("v2", next, "west")?, &first, &save).await?;
    assert_eq!((entrances.shares(PUBLIC), entrances.shares(PRIVATE)), (vec![all_to(next); 2], vec![BTreeMap::new(), all_to(next)]), "calls end at one proxy where they begin at the other");
    Ok(())
}

// --- [ENTRY_POINTS]

#[rstest]
#[case::certificates_turned_on(PUBLIC, TLS, [PUBLIC, TLS])]
#[case::certificates_turned_off(TLS, PUBLIC, [PUBLIC, EDGE])]
#[case::behind_a_tunnel(PUBLIC, EDGE, [PUBLIC, EDGE])]
#[tokio::test]
async fn visitors_reach_the_former_backend_where_a_failed_switch_would_have_sent_them(
    #[case] former: EntryPoint<'static>,
    #[case] next: EntryPoint<'static>,
    #[case] open: [EntryPoint<'static>; 2],
) -> Result<(), Box<dyn Error>> {
    let [internal, current, failing] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let administration = || Route { entry_point: PRIVATE.into(), ..led("admin.example.com", "v1", [internal]) };
    entrances.switch([Route { entry_point: former.into(), ..orders("v1", [current]) }, administration()], &point).await?;
    entrances.change(|traefik| {
        traefik.entry_points = open.iter().chain([&PRIVATE]).map(|entry_point| entry_point.name).collect();
        traefik.invalid.insert(failing);
    });
    let failed = entrances.switch([Route { entry_point: next.into(), ..orders("v2", [failing]) }, administration()], &point).await;
    assert_matches!(failed, Err(SwitchError::Returned { unsaved: None, .. }), "Traefik refuses {failing}");
    let reached = [PUBLIC, TLS, EDGE, PRIVATE].map(|entry_point| (entry_point.name, entrances.shares(entry_point).into_iter().flatten().collect::<BTreeMap<_, _>>()));
    let expected = [PUBLIC, TLS, EDGE].map(|entry_point| {
        let is_visited = open.contains(&entry_point) && [former, next].contains(&entry_point);
        (entry_point.name, if is_visited { all_to(current) } else { BTreeMap::new() })
    });
    let expected = [expected.as_slice(), &[(PRIVATE.name, all_to(internal))]].concat();
    assert_eq!(reached.as_slice(), expected, "from {} to {} with {:?} open", former.name, next.name, open.map(|entry_point| entry_point.name));
    Ok(())
}

// --- [BACKENDS]

#[rstest]
#[case::with_a_probe_each([Some("/ready"), Some("/live"), Some("/ready")], true)]
#[case::with_one_that_has_none([Some("/ready"), Some("/live"), None], false)]
#[tokio::test]
async fn a_revision_gets_its_weight_whatever_probes_its_backends_have(#[case] probes: [Option<&str>; 3], #[case] passes_health: bool) -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let stable = (1..).zip(probes).map(|(number, probe)| match probe {
        Some(path) => probed(backend(number), path),
        None => Backend { endpoint: backend(number).into(), .. },
    });
    let stable = Revision { weight: NonZero::new(3).ok_or("weight")?, backends: stable.collect() };
    let candidate = Revision { backends: [probed(backend(4), "/ready")].into(), .. };
    let route = Route { revisions: BTreeMap::from([("v1".to_owned(), stable), ("v2".to_owned(), candidate)]), ..orders("v1", []) };
    entrances.switch([route.clone()], &point).await?;
    assert_eq!(entrances.shares(PUBLIC), [(1..=4).map(|number| (backend(number).to_string(), 0.25)).collect::<BTreeMap<_, _>>()], "three quarters for three backends, one for the fourth");
    let (loaded, _) = entrances.proxies(&point).each(async |_, proxy| proxy.loaded().await).await;
    assert_eq!(loaded.values().map(|loaded| loaded.revisions(&route.name())).collect::<Vec<_>>(), [BTreeSet::from(["v1", "v2"])]);
    assert_eq!(entrances.traefiks.values().map(|traefik| traefik.lock().passes_health("http", &route.name())).collect::<Vec<_>>(), [passes_health]);
    Ok(())
}

#[tokio::test]
async fn a_backend_that_gives_no_answer_keeps_its_part_and_is_checked_earlier_than_the_others() -> Result<(), Box<dyn Error>> {
    let [first, second, candidate] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let split = |weight: u32| {
        let revisions = BTreeMap::from([
            ("v1".to_owned(), Revision { backends: [first, second].map(|backend| probed(backend, "/ready")).into(), .. }),
            ("v2".to_owned(), Revision { weight: NonZero::new(weight).unwrap_or(NonZero::<u32>::MIN), backends: [probed(candidate, "/ready")].into() }),
        ]);
        [Route { revisions, ..orders("v1", []) }]
    };
    let intervals = || {
        let traefiks = entrances.traefiks.values().map(|traefik| traefik.lock()).collect::<Vec<_>>();
        let services = traefiks.iter().flat_map(|traefik| traefik.entries("http", "services")).filter(|(_, service)| service.pointer("/loadBalancer/healthCheck").is_some());
        let interval = |service: &Value, name: &str| service.pointer(&format!("/loadBalancer/healthCheck/{name}")).and_then(Value::as_str).map(str::parse::<SignedDuration>).transpose();
        services.map(|(_, service)| Ok((interval(service, "interval")?, interval(service, "unhealthyInterval")?))).collect::<Result<Vec<_>, jiff::Error>>()
    };
    let regular = (Some(SignedDuration::from_secs(5)), None);
    entrances.switch(split(1), &point).await?;
    assert_eq!(intervals()?, [regular, regular]);

    entrances.change(|traefik| traefik.down.extend([first]));
    let shifted = entrances.switch(split(3), &point).await?;
    let shares = [(first, 0.125), (second, 0.125), (candidate, 0.75)].map(|(backend, share)| (backend.to_string(), share));
    assert_eq!(entrances.shares(PUBLIC), [BTreeMap::from(shares)]);
    let early = (Some(SignedDuration::from_millis(500)), Some(SignedDuration::from_secs(5)));
    assert_eq!(intervals()?, [regular, regular, early], "Traefik takes {first} for up after the change, until it looks");
    entrances.change(|traefik| traefik.down.clear());
    assert_eq!(entrances.switch(split(3), &point).await?, shifted, "{first} is back without another change");
    Ok(())
}

#[tokio::test]
async fn backends_of_an_app_that_is_down_can_leave_and_the_last_one_that_answers_cannot() -> Result<(), Box<dyn Error>> {
    let [first, second, search] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    entrances.switch([orders("v1", [first, second])], &point).await?;
    entrances.change(|traefik| traefik.down.extend([second]));
    let refused = entrances.switch([orders("v1", [second])], &point).await;
    let Err(SwitchError::Refused(Failure::Proxies(failures))) = refused else { return Err(format!("{first} still answers: {refused:?}").into()) };
    assert_matches!(failures.get("web"), Some(RouteError::Unready(backends)) if backends.keys().map(|request| &request.endpoint).eq([&Endpoint::from(second)]));

    entrances.change(|traefik| traefik.down.extend([first]));
    let release = BTreeMap::from([(FILE.to_owned(), Routes::new([orders("v1", [second])])?), ("search".to_owned(), Routes::new([led("search.example.com", "v1", [search])])?)]);
    let earlier = entrances.states.borrow().clone();
    entrances.proxies(&point).switch(|_| release.clone(), &earlier, async |states| entrances.save(states, &point).await).await?;
    assert_eq!(entrances.shares(PUBLIC), [BTreeMap::from([second, search].map(|backend| (backend.to_string(), 1.0)))], "an app that is down holds up no other");
    let moved = entrances.switch([Route { entry_point: EDGE.into(), ..orders("v1", [second]) }], &point).await;
    assert_matches!(moved, Err(SwitchError::Refused(Failure::Proxies(_))), "a route at another entry point is a new one, and nobody answers for it");
    Ok(())
}

#[tokio::test]
async fn a_backend_that_leaves_is_asked_only_where_no_other_one_answers() -> Result<(), Box<dyn Error>> {
    let [gone, stays, next] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let asked_for = async |backends: &[SocketAddr]| {
        entrances.change(|traefik| traefik.asked.clear());
        entrances.switch([orders("v1", backends.iter().copied())], &point).await?;
        Ok::<_, SwitchError<String>>(entrances.traefiks.values().flat_map(|traefik| traefik.lock().asked.clone()).collect::<Vec<_>>())
    };
    asked_for(&[gone, stays]).await?;
    entrances.change(|traefik| traefik.down.extend([gone]));
    assert_eq!(asked_for(&[stays, next]).await?, [stays, next].map(|backend| backend.to_string()), "a copy that is gone answers after the timeout of its probe alone");
    entrances.change(|traefik| traefik.down.extend([stays, next]));
    assert_eq!(asked_for(&[next]).await?, [stays, next].map(|backend| backend.to_string()), "nobody answers, so the last ones that did are asked");
    Ok(())
}

#[rstest]
#[case::http(true)]
#[case::tcp(false)]
fn a_visitor_waits_for_a_connection_as_long_as_a_probe_also_with_a_single_backend(#[case] is_http: bool) -> Result<(), Box<dyn Error>> {
    let route = orders("v1", [backend(1)]);
    let routes = Routes::new([Route { http: route.http.filter(|_| is_http), ..route }])?;
    let files = Startup { directory: DIRECTORY, entry_points: &[PUBLIC], routes: &[(FILE, &routes)], .. }.files();
    let document = files.values().map(|contents| String::from_utf8(contents.expose_secret().to_vec())).collect::<Result<String, _>>()?;
    assert!(document.contains(&format!(r#""dialTimeout":"{}ns""#, TIMEOUT.as_nanos())), "{document}");
    Ok(())
}

#[rstest]
#[case::http(Check::Http { path: "/ready".to_owned(), expected: Expected::Success }, Protocol::Http2, Some(HOST))]
#[case::grpc(Check::Grpc { service: Some("orders.v1.Orders".to_owned()) }, Protocol::Http2, Some(HOST))]
#[case::tcp(Check::Connection, Protocol::Http1, None)]
#[tokio::test]
async fn a_new_backend_one_proxy_cannot_use_stops_the_switch_before_anything_changes(#[case] check: Check, #[case] protocol: Protocol, #[case] hostname: Option<&str>) -> Result<(), Box<dyn Error>> {
    let [current, next] = [1, 2].map(backend);
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let probe = Probe { check, interval: INTERVAL, timeout: TIMEOUT };
    let route = |revision: &str, backend: SocketAddr| {
        let backends = [Backend { endpoint: backend.into(), protocol, probe: Some(probe.clone()) }].into();
        let Route { http, entry_point, .. } = orders(revision, []);
        [Route { entry_point, http: http.filter(|_| hostname.is_some()), revisions: BTreeMap::from([(revision.to_owned(), Revision { backends, .. })]) }]
    };
    entrances.switch(route("v1", current), &point).await?;
    let (recorded, request) = (entrances.states.borrow().clone(), HealthRequest { hostname: hostname.map(str::to_owned), endpoint: next.into(), protocol, probe: probe.clone() });
    entrances.traefiks.get("west").ok_or("west")?.lock().refused.insert(request.clone());
    let refused = entrances.switch(route("v2", next), &point).await;
    let Err(SwitchError::Refused(Failure::Proxies(failures))) = refused else { return Err(format!("{next} takes over: {refused:?}").into()) };
    let expected = BTreeMap::from([(request, Ok(StatusCode::SERVICE_UNAVAILABLE))]);
    assert_matches!(failures.iter().collect::<Vec<_>>()[..], [(proxy, RouteError::Unready(backends))] if proxy == "west" && *backends == expected, "the other proxy could use {next}");
    assert_eq!((entrances.shares(PUBLIC), entrances.states.into_inner()), (vec![all_to(current); 2], recorded), "{current} serves on");
    Ok(())
}
