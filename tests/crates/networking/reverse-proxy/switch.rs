use core::cell::RefCell;
use core::{assert_matches, error::Error, iter, mem, net::SocketAddr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use http::StatusCode;
use jiff::SignedDuration;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretSlice};
use serde_json::{Value, json};
use tokio::time::Instant;
use zirbana_faults::{Failpoint, Fault, block_on_paused, sweep};
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Tls};
use zirbana_reverse_proxy::traefik::{
    Administration, Check, Connection, Expected, Failure, HealthRequest, Host, HttpBackend, HttpRoute, Probe, Protocol, Proxies, Proxy, Question, Revision, Route, RouteError, RouteState, SwitchError,
    TcpBackend, TcpRoute, Unreadiness, UnreadyBackend,
};

// --- [VALUES] --------------------------------------------------------------------------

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
    invalid: BTreeSet<SocketAddr>,
    routed: Vec<BTreeSet<String>>,
}

impl Traefik {
    fn entries(&self, layer: &str, section: &str) -> impl Iterator<Item = (&String, &Value)> { self.files.values().filter_map(move |file| file.get(layer)?.get(section)?.as_object()).flatten() }

    // --- [API]

    fn report(&self) -> Value {
        let sections = [("http", "routers", "routers"), ("http", "middlewares", "middlewares"), ("http", "services", "services"), ("tcp", "routers", "tcpRouters"), ("tcp", "services", "tcpServices")];
        let reported = sections.map(|(layer, section, key)| (key, self.entries(layer, section).map(|(name, entry)| (format!("{name}@file"), self.with_status(layer, entry))).collect::<Value>()));
        reported.into_iter().collect()
    }

    fn with_status(&self, layer: &str, entry: &Value) -> Value {
        let texts = |key: &str| entry.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        let absent = texts("entryPoints").filter(|name| !self.entry_points.contains(name)).map(|name| format!("entryPoint {name:?} doesn't exist"));
        let invalid = servers(entry).filter(|server| is_among(server, &self.invalid)).map(|server| format!("error parsing server {server}"));
        let children = entry.pointer("/weighted/services").and_then(Value::as_array).filter(|_| entry.pointer("/weighted/healthCheck").is_some()).into_iter().flatten();
        let unprobed =
            children.filter_map(|child| child.get("name")?.as_str()).filter(|child| !self.passes_health(layer, child)).map(|child| format!("child service {child} not a healthcheck.StatusUpdater"));
        let errors = absent.chain(invalid).chain(unprobed).collect::<Vec<_>>();
        let status = servers(entry).map(|server| (server, if is_among(server, &self.down) { "DOWN" } else { "UP" })).collect::<Value>();
        let state = [("serverStatus".to_owned(), status), ("error".to_owned(), errors.into())];
        entry.as_object().cloned().into_iter().flatten().chain(state).collect()
    }

    fn passes_health(&self, layer: &str, service: &str) -> bool {
        let found = self.entries(layer, "services").find(|(name, _)| *name == service);
        found.is_some_and(|(_, service)| ["/loadBalancer/healthCheck", "/weighted/healthCheck"].iter().any(|health| service.pointer(health).is_some()))
    }

    // --- [VISITORS]

    fn shares(&self, entry_point: EntryPoint<'_>) -> BTreeMap<String, f64> {
        let layers = ["http", "tcp"].into_iter();
        let routers = layers.flat_map(|layer| self.entries(layer, "routers").map(move |(_, router)| (layer, router)));
        let entered = routers.filter(|(_, router)| router.get("entryPoints").and_then(Value::as_array).is_some_and(|names| names.contains(&entry_point.name.into())));
        entered.filter_map(|(layer, router)| Some(self.split(layer, router.get("service")?.as_str()?, 1.0))).flatten().collect()
    }

    fn split(&self, layer: &str, service: &str, share: f64) -> Vec<(String, f64)> {
        let Some((_, service)) = self.entries(layer, "services").find(|(name, _)| *name == service) else { return Vec::new() };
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

fn servers(service: &Value) -> impl Iterator<Item = &str> {
    let servers = service.pointer("/loadBalancer/servers").and_then(Value::as_array).into_iter().flatten();
    servers.filter_map(|server| server.get("url").or_else(|| server.get("address"))?.as_str())
}

fn is_among(server: &str, backends: &BTreeSet<SocketAddr>) -> bool { backends.iter().any(|backend| server.ends_with(&backend.to_string())) }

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
        let decode = |contents: &SecretSlice<u8>| serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_slice(contents.expose_secret()));
        let decoded = files.iter().map(|(path, contents)| Ok((path.clone(), contents.as_ref().map(decode).transpose()?))).collect::<Result<Vec<_>, RouteError>>()?;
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

    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError> {
        let is_listing = url.contains("/api/entrypoints");
        let answer = self.call(|traefik| if is_listing { traefik.entry_points.iter().map(|name| json!({ "name": name, "address": ":0" })).collect() } else { traefik.report() });
        Ok(answer.await?.to_string().into_bytes())
    }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> {
        let answer = |traefik: &mut Traefik| {
            let is_up = |request: &HealthRequest| !is_among(&request.endpoint.to_string(), &traefik.down) && !traefik.refused.contains(request);
            requests.iter().map(|request| Ok(if is_up(request) { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE })).collect()
        };
        self.call(answer).await
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(Vec::new()) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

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
            Proxy { host, administration: Administration { .. }, directory: "/routes".to_owned() }
        };
        Proxies { members: self.traefiks.iter().map(|(name, traefik)| (name.clone(), proxy(traefik))).collect(), loads_within: WITHIN, interchangeable: &[PUBLIC, TLS, EDGE], .. }
    }

    fn change(&self, change: impl Fn(&mut Traefik)) { self.traefiks.values().for_each(|traefik| change(&mut traefik.lock())); }

    fn shares(&self, entry_point: EntryPoint<'_>) -> Vec<BTreeMap<String, f64>> { self.traefiks.values().map(|traefik| traefik.lock().shares(entry_point)).collect() }

    fn unrecorded(&self) -> serde_json::Result<BTreeSet<(String, String)>> {
        let states = self.states.borrow();
        let covered = self.traefiks.iter().map(|(name, traefik)| {
            let next = states.values().filter(|state| matches!(state, RouteState::Switching(_))).filter_map(|state| state.changes()?.get(name)).map(|change| &change.next);
            let recorded = states.values().filter_map(|state| state.routes(name)).chain(next).map(serde_json::to_string).collect::<Result<String, _>>()?;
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

    async fn switch(&self, routes: Vec<Route<'_>>, point: &Arc<Failpoint>) -> Result<BTreeMap<String, RouteState<String>>, SwitchError<String>> {
        let earlier = self.states.borrow().clone();
        self.proxies(point).switch(|_| BTreeMap::from([(FILE.to_owned(), routes.clone())]), &earlier, async |states| self.save(states, point).await).await
    }
}

fn backend(number: u8) -> SocketAddr { ([192, 0, 2, number], 8080).into() }

fn probed(backend: SocketAddr, path: &str) -> HttpBackend {
    let check = Check::Http { path: path.to_owned(), expected: Expected::Success };
    HttpBackend { endpoint: backend.into(), probe: Some(Probe { check, interval: INTERVAL, timeout: TIMEOUT }), .. }
}

fn orders(entry_point: EntryPoint<'static>, revision: &'static str, backends: Vec<HttpBackend>) -> Route<'static> {
    HttpRoute { entry_point, host: Some(HOST), revisions: BTreeMap::from([(revision, Revision { backends, .. })]), .. }.into()
}

fn all_to(backend: SocketAddr) -> BTreeMap<String, f64> { BTreeMap::from([(backend.to_string(), 1.0)]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [TRANSITIONS]

#[rstest]
#[case::to_a_later_file("api", "web")]
#[case::to_an_earlier_file("web", "api")]
#[tokio::test]
async fn a_route_that_moves_between_two_files_has_one_of_them_after_every_write(#[case] former: &str, #[case] next: &str) -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["edge"]), Failpoint::off());
    let kept = || {
        let revisions = BTreeMap::from([("v1", Revision { backends: vec![probed(backend(1), "/ready")], .. })]);
        Route::from(HttpRoute { entry_point: PUBLIC, host: Some("kept.example.com"), revisions, .. })
    };
    let moving = |revision, number| orders(PUBLIC, revision, vec![probed(backend(number), "/ready")]);
    let gaps = || {
        let written = entrances.traefiks.values().flat_map(|traefik| mem::take(&mut traefik.lock().routed));
        written.filter(|routers| !routers.iter().any(|router| router.contains(HOST))).collect::<Vec<_>>()
    };
    let proxies = entrances.proxies(&point);
    let first = proxies.switch(|_| BTreeMap::from([(former.to_owned(), vec![kept(), moving("v1", 2)])]), &BTreeMap::new(), async |_| Ok(())).await?;
    assert_eq!(gaps(), Vec::<BTreeSet<String>>::new(), "first routes");
    let moved = |_: &String| BTreeMap::from([(former.to_owned(), vec![kept()]), (next.to_owned(), vec![moving("v2", 3)])]);
    let second = proxies.switch(moved, &first, async |_| Ok(())).await?;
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
    let release = |revision, backend| vec![orders(PUBLIC, revision, vec![probed(backend, "/ready")])];
    let swept = sweep(fault, 1, async |point| -> Result<(), Box<dyn Error>> {
        let (entrances, whole) = (Entrances::new(["east", "north", "west"]), Failpoint::off());
        entrances.switch(release("v1", first), &whole).await?;
        let outcome = point.run(entrances.switch(release("v2", second), point)).await;
        assert_eq!(entrances.unrecorded()?, BTreeSet::new(), "{point}, and the owner of the backends reads the store");
        match outcome {
            Some(Ok(_) | Err(SwitchError::Unsaved(_))) => assert_eq!(entrances.shares(PUBLIC), vec![all_to(second); 3], "{point}"),
            Some(Err(SwitchError::Refused(_) | SwitchError::Returned { .. })) => assert_eq!(entrances.shares(PUBLIC), vec![all_to(first); 3], "{point}"),
            Some(Err(SwitchError::Unrestored { .. })) | None => {}
        }
        let states = entrances.switch(release("v3", third), &whole).await?;
        assert_eq!(entrances.shares(PUBLIC), vec![all_to(third); 3], "{point}, then the next release");
        entrances.proxies(&whole).restore(&states, async |states| entrances.save(states, &whole).await).await?;
        let returned = entrances.shares(PUBLIC);
        assert!([first, second].map(|former| vec![all_to(former); 3]).contains(&returned), "{point}, then taken back to {returned:?}");
        Ok(())
    });
    block_on_paused(swept)?.map_err(|broken| broken.to_string())?;
    Ok(())
}

#[rstest]
#[case::before_it_got_its_files(2)]
#[case::after_it_got_its_files(3)]
fn a_proxy_whose_host_went_away_is_given_up_long_before_the_time_it_has_to_load(#[case] call: usize) -> Result<(), Box<dyn Error>> {
    const LOADS_WITHIN: Duration = Duration::from_mins(1);
    let release = |revision, number| vec![orders(PUBLIC, revision, vec![probed(backend(number), "/ready")])];
    let switching = async {
        let (entrances, whole, gone) = (Entrances::new(["web"]), Failpoint::off(), Fault::Unreachable.at(call));
        let recorded = entrances.switch(release("v1", 1), &whole).await?;
        let (proxies, started) = (Proxies { loads_within: LOADS_WITHIN, ..entrances.proxies(&gone) }, Instant::now());
        let next = |_: &String| BTreeMap::from([(FILE.to_owned(), release("v2", 2))]);
        let ended = proxies.switch(next, &recorded, async |states| entrances.save(states, &whole).await).await;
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
    let recorded = entrances.switch(vec![orders(PUBLIC, "v1", vec![probed(current, "/ready")])], &point).await?;
    entrances.change(|traefik| {
        traefik.invalid.insert(next);
        traefik.files.values_mut().for_each(|file| *file = file.to_string().replace(&current.to_string(), &left.to_string()).parse().unwrap_or_default());
    });
    assert_eq!(entrances.shares(PUBLIC), [all_to(left)], "the file no longer holds what is recorded");
    let release = |_: &String| BTreeMap::from([(FILE.to_owned(), vec![orders(PUBLIC, "v2", vec![probed(next, "/ready")])])]);
    let failed = entrances.proxies(&point).switch(release, &recorded, async |_| Ok(())).await;
    assert_matches!(failed, Err(SwitchError::Returned { unsaved: None, .. }), "Traefik refuses {next}");
    assert_eq!(entrances.shares(PUBLIC), [all_to(current)]);
    Ok(())
}

#[tokio::test]
async fn a_proxy_that_is_left_out_stays_in_the_state_until_it_is_taken_out() -> Result<(), Box<dyn Error>> {
    let [first, second, third] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let release = |revision, backend| BTreeMap::from([(FILE.to_owned(), vec![orders(PUBLIC, revision, vec![probed(backend, "/ready")])])]);
    let east = || {
        let proxies = entrances.proxies(&point);
        Proxies { members: proxies.members.into_iter().filter(|(name, _)| name == "east").collect(), ..proxies }
    };
    let save = async |states: &BTreeMap<String, RouteState<String>>| entrances.save(states, &point).await;
    let both = entrances.proxies(&point).switch(|_| release("v1", first), &BTreeMap::new(), &save).await?;
    let one = east().switch(|_| release("v2", second), &both, &save).await?;
    assert_eq!(entrances.shares(PUBLIC), [all_to(second), all_to(first)], "west still leads to {first}, and the state says so");

    let unanswered = async |states: &BTreeMap<String, RouteState<String>>| entrances.save(states, &point).await.and(Err(io::Error::other("the store took it and gave no answer")));
    let refused = entrances.proxies(&point).switch(|_| release("v3", third), &one, unanswered).await;
    assert_matches!(refused, Err(SwitchError::Refused(Failure::Storage(_))));
    let interrupted = entrances.states.borrow().clone();
    let unknown = east().switch(|_| release("v3", third), &interrupted, &save).await;
    let Err(SwitchError::Unrestored { failure: None, restoring: Failure::Proxies(failures) }) = unknown else { return Err(format!("nobody knows what west serves: {unknown:?}").into()) };
    assert_matches!(failures.iter().collect::<Vec<_>>()[..], [(name, RouteError::LeftOut)] if name == "west");
    assert_eq!(entrances.shares(PUBLIC), [all_to(second), all_to(first)], "nothing was touched");

    let withdrawn = interrupted.into_iter().map(|(file, state)| (file, state.without(&"west".to_owned()))).collect();
    let alone = east().switch(|_| release("v3", third), &withdrawn, async |_| Ok(())).await?;
    assert_eq!(alone.values().flat_map(RouteState::served).map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["east"]);
    assert_eq!(entrances.shares(PUBLIC), [all_to(third), all_to(first)]);
    Ok(())
}

#[tokio::test]
async fn a_release_costs_four_calls_at_each_proxy_and_one_that_changes_nothing_costs_none() -> Result<(), Box<dyn Error>> {
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let routes = vec![orders(PUBLIC, "v1", vec![probed(backend(1), "/ready"), probed(backend(2), "/ready")])];
    let first = entrances.switch(routes.clone(), &point).await?;
    assert_eq!(point.calls(), 2 * 4 + 2, "each proxy is read, asks, gets its files and is read again, and the state is saved twice");
    let (loaded, unanswered) = entrances.proxies(&point).answering(WITHIN).await;
    assert_eq!(unanswered.len(), 0, "both answer");
    let (before, proxies) = (point.calls(), Proxies { loaded, ..entrances.proxies(&point) });
    let again = proxies.switch(|_| BTreeMap::from([(FILE.to_owned(), routes.clone())]), &first, async |states| entrances.save(states, &point).await).await?;
    assert_eq!((again, point.calls()), (first, before), "neither a proxy, a backend nor the store is asked");
    Ok(())
}

#[tokio::test]
async fn a_backend_moves_between_proxies_of_its_own_files_in_one_step() -> Result<(), Box<dyn Error>> {
    let [current, next] = [1, 2].map(backend);
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let calls = |revision: &'static str, backend: SocketAddr| {
        let backends = vec![TcpBackend { endpoint: backend.into(), .. }];
        Route::from(TcpRoute { entry_point: PRIVATE, revisions: BTreeMap::from([(revision, Revision { backends, .. })]) })
    };
    let step = |revision: &'static str, backend: SocketAddr, caller: &'static str| {
        move |proxy: &String| {
            let called = (proxy == caller).then(|| ("calls".to_owned(), vec![calls(revision, backend)]));
            iter::once((FILE.to_owned(), vec![orders(PUBLIC, revision, vec![probed(backend, "/ready")])])).chain(called).collect::<BTreeMap<_, _>>()
        }
    };
    let save = async |states: &BTreeMap<String, RouteState<String>>| entrances.save(states, &point).await;
    let first = entrances.proxies(&point).switch(step("v1", current, "east"), &BTreeMap::new(), &save).await?;
    assert_eq!(entrances.shares(PRIVATE), [all_to(current), BTreeMap::new()]);
    entrances.proxies(&point).switch(step("v2", next, "west"), &first, &save).await?;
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
    let administration =
        |backend| Route::from(HttpRoute { entry_point: PRIVATE, host: Some("admin.example.com"), revisions: BTreeMap::from([("v1", Revision { backends: vec![probed(backend, "/ready")], .. })]), .. });
    entrances.switch(vec![orders(former, "v1", vec![probed(current, "/ready")]), administration(internal)], &point).await?;
    entrances.change(|traefik| {
        traefik.entry_points = open.iter().chain([&PRIVATE]).map(|entry_point| entry_point.name).collect();
        traefik.invalid.insert(failing);
    });
    let failed = entrances.switch(vec![orders(next, "v2", vec![probed(failing, "/ready")]), administration(internal)], &point).await;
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
        None => HttpBackend { endpoint: backend(number).into(), .. },
    });
    let stable = Revision { weight: NonZero::new(3).ok_or("weight")?, backends: stable.collect() };
    let candidate = Revision { backends: vec![probed(backend(4), "/ready")], .. };
    let route = HttpRoute { entry_point: PUBLIC, host: Some(HOST), revisions: BTreeMap::from([("v1", stable), ("v2", candidate)]), .. };
    entrances.switch(vec![route.clone().into()], &point).await?;
    assert_eq!(entrances.shares(PUBLIC), [(1..=4).map(|number| (backend(number).to_string(), 0.25)).collect::<BTreeMap<_, _>>()], "three quarters for three backends, one for the fourth");
    let (loaded, _) = entrances.proxies(&point).answering(WITHIN).await;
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
            ("v1", Revision { backends: vec![probed(first, "/ready"), probed(second, "/ready")], .. }),
            ("v2", Revision { weight: NonZero::new(weight).unwrap_or(NonZero::<u32>::MIN), backends: vec![probed(candidate, "/ready")] }),
        ]);
        vec![HttpRoute { entry_point: PUBLIC, host: Some(HOST), revisions, .. }.into()]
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
    assert_eq!(intervals()?, [early, regular, regular], "Traefik takes {first} for up after the change, until it looks");
    entrances.change(|traefik| traefik.down.clear());
    assert_eq!(entrances.switch(split(3), &point).await?, shifted, "{first} is back without another change");
    Ok(())
}

#[tokio::test]
async fn backends_of_an_app_that_is_down_can_leave_and_the_last_one_that_answers_cannot() -> Result<(), Box<dyn Error>> {
    let [first, second, search] = [1, 2, 3].map(backend);
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let to = |backends: &[SocketAddr]| vec![orders(PUBLIC, "v1", backends.iter().map(|backend| probed(*backend, "/ready")).collect())];
    entrances.switch(to(&[first, second]), &point).await?;
    entrances.change(|traefik| traefik.down.extend([second]));
    let refused = entrances.switch(to(&[second]), &point).await;
    let Err(SwitchError::Refused(Failure::Proxies(failures))) = refused else { return Err(format!("{first} still answers: {refused:?}").into()) };
    let question = Question::Http { protocol: Protocol::Http1, hostname: Some(HOST.to_owned()), path: "/ready".to_owned() };
    let silent = UnreadyBackend { request: HealthRequest { endpoint: second.into(), question, timeout: TIMEOUT }, reason: Unreadiness::Status(StatusCode::SERVICE_UNAVAILABLE) };
    assert_matches!(failures.get("web"), Some(RouteError::Unready(backends)) if *backends == [silent]);

    entrances.change(|traefik| traefik.down.extend([first]));
    let searching = HttpRoute { entry_point: PUBLIC, host: Some("search.example.com"), revisions: BTreeMap::from([("v1", Revision { backends: vec![probed(search, "/ready")], .. })]), .. };
    let earlier = entrances.states.borrow().clone();
    let release = |_: &String| BTreeMap::from([(FILE.to_owned(), to(&[second])), ("search".to_owned(), vec![searching.clone().into()])]);
    entrances.proxies(&point).switch(release, &earlier, async |states| entrances.save(states, &point).await).await?;
    assert_eq!(entrances.shares(PUBLIC), [BTreeMap::from([second, search].map(|backend| (backend.to_string(), 1.0)))], "an app that is down holds up no other");
    Ok(())
}

#[rstest]
#[case::http(Question::Http { protocol: Protocol::Http2, hostname: Some(HOST.to_owned()), path: "/ready".to_owned() })]
#[case::grpc(Question::Grpc { service: "orders.v1.Orders".to_owned() })]
#[case::grpc_as_traefik_asks(Question::Grpc { service: String::new() })]
#[case::tcp(Question::Connection)]
#[tokio::test]
async fn a_new_backend_one_proxy_cannot_use_stops_the_switch_before_anything_changes(#[case] question: Question) -> Result<(), Box<dyn Error>> {
    let [current, next] = [1, 2].map(backend);
    let (entrances, point) = (Entrances::new(["east", "west"]), Failpoint::off());
    let route = |revision, backend: SocketAddr| match &question {
        Question::Connection => {
            let backends = vec![TcpBackend { endpoint: backend.into(), probe: Some(Probe { check: Connection, interval: INTERVAL, timeout: TIMEOUT }) }];
            Route::from(TcpRoute { entry_point: PUBLIC, revisions: BTreeMap::from([(revision, Revision { backends, .. })]) })
        }
        Question::Http { .. } => orders(PUBLIC, revision, vec![HttpBackend { protocol: Protocol::Http2, ..probed(backend, "/ready") }]),
        Question::Grpc { .. } => {
            let check = Check::Grpc { service: Some("orders.v1.Orders".to_owned()) };
            orders(PUBLIC, revision, vec![HttpBackend { endpoint: backend.into(), protocol: Protocol::Http2, probe: Some(Probe { check, interval: INTERVAL, timeout: TIMEOUT }) }])
        }
    };
    entrances.switch(vec![route("v1", current)], &point).await?;
    let (recorded, request) = (entrances.states.borrow().clone(), HealthRequest { endpoint: next.into(), question: question.clone(), timeout: TIMEOUT });
    let west = entrances.traefiks.get("west").ok_or("west")?;
    west.lock().refused.insert(request.clone());
    let refused = entrances.switch(vec![route("v2", next)], &point).await;
    let Err(SwitchError::Refused(Failure::Proxies(failures))) = refused else { return Err(format!("{next} takes over: {refused:?}").into()) };
    let unready = failures.into_iter().map(|(proxy, failure)| match failure {
        RouteError::Unready(backends) => Ok((proxy, backends)),
        other => Err(other),
    });
    let expected = UnreadyBackend { request, reason: Unreadiness::Status(StatusCode::SERVICE_UNAVAILABLE) };
    assert_eq!(unready.collect::<Result<Vec<_>, _>>()?, [("west".to_owned(), vec![expected])], "the other proxy could use {next}");
    assert_eq!((entrances.shares(PUBLIC), entrances.states.into_inner()), (vec![all_to(current); 2], recorded), "{current} serves on");
    Ok(())
}

#[test]
fn a_resume_names_the_backend_that_stays_unhealthy_within_its_time() -> Result<(), Box<dyn Error>> {
    const LAST_REQUEST: Duration = Duration::from_secs(5);
    let (entrances, point) = (Entrances::new(["web"]), Failpoint::off());
    let (resumed, took) = block_on_paused(async {
        let states = entrances.switch(vec![orders(PUBLIC, "v1", vec![probed(backend(1), "/ready")])], &point).await?;
        entrances.change(|traefik| {
            traefik.files.clear();
            traefik.down.insert(backend(1));
        });
        let (proxies, started) = (entrances.proxies(&point), Instant::now());
        let proxy = proxies.members.get("web").ok_or("web")?;
        let recorded = states.iter().filter_map(|(file, state)| Some((file.as_str(), state.routes(&"web".to_owned())?)));
        Ok::<_, Box<dyn Error>>((proxy.resume(recorded, WITHIN).await, started.elapsed()))
    })??;
    let question = Question::Http { protocol: Protocol::Http1, hostname: Some(HOST.to_owned()), path: "/ready".to_owned() };
    let unready = UnreadyBackend { request: HealthRequest { endpoint: backend(1).into(), question, timeout: TIMEOUT }, reason: Unreadiness::Reported(Some("DOWN".to_owned())) };
    assert_matches!(&resumed, Err(RouteError::Unready(backends)) if *backends == [unready], "{} stays down", backend(1));
    assert_eq!(entrances.shares(PUBLIC), [all_to(backend(1))], "its route is back all the same");
    assert!(took <= WITHIN + LAST_REQUEST, "one last request may outlast {WITHIN:?}, and this took {took:?}");
    Ok(())
}
