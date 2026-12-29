use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::{assert_matches, error::Error, net::SocketAddr, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use http::StatusCode;
use rstest::rstest;
use serde_json::{Map, Value};
use tokio::sync::Mutex;
use tokio::time::Instant;
use zirbana_faults::paused;
use zirbana_reverse_proxy::traefik::startup::EntryPoint;
use zirbana_reverse_proxy::traefik::{
    Administration, Backend, Expected, HealthRequest, Host, Probe, Proxy, Release, Route, RouteError, Routes, Switch, SwitchError, Switched, Unreadiness, UnreadyBackend,
};

// --- [VALUES] --------------------------------------------------------------------------

const FILE: &str = "orders";
const LOADS_WITHIN: Duration = Duration::from_secs(10);

const PRIVATE: EntryPoint<'static> = EntryPoint { name: "private", port: 8081, .. };
const PUBLIC: EntryPoint<'static> = EntryPoint { name: "public", port: 80, .. };
const EDGE: EntryPoint<'static> = EntryPoint { name: "edge", port: 8082, .. };

// --- [FIXTURES] ------------------------------------------------------------------------

struct Folder {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    status: StatusCode,
    reported: &'static str,
    checked: AtomicUsize,
    connected: Mutex<BTreeSet<SocketAddr>>,
    hides_connections: AtomicBool,
    unloadable: Mutex<BTreeSet<&'static str>>,
}

impl Folder {
    fn proxy(status: StatusCode, reported: &'static str) -> Proxy<Self> {
        let host =
            Self { files: Mutex::default(), status, reported, checked: AtomicUsize::new(0), connected: Mutex::default(), hides_connections: AtomicBool::new(false), unloadable: Mutex::default() };
        Proxy { host, administration: Administration { .. }, directory: "/routes".to_owned() }
    }

    fn loaded(&self, contents: &[u8], unloadable: &BTreeSet<&str>) -> Result<Vec<(String, String, Value)>, RouteError> {
        let file = serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_slice(contents))?;
        let sections = file.get("http").and_then(Value::as_object).into_iter().flatten();
        let entries = sections.flat_map(|(section, entries)| entries.as_object().into_iter().flatten().map(move |(name, entry)| (section.clone(), format!("{name}@file"), entry.clone())));
        let is_unloadable = |entry: &Value| unloadable.iter().any(|text| entry.to_string().contains(text));
        Ok(entries.map(|(section, name, entry)| (section, name, self.with_status(entry, is_unloadable))).collect())
    }

    fn with_status(&self, mut entry: Value, is_unloadable: impl Fn(&Value) -> bool) -> Value {
        let errors = is_unloadable(&entry).then(|| Value::from(vec!["unloadable"]));
        let servers = entry.pointer("/loadBalancer/servers").and_then(Value::as_array).into_iter().flatten();
        let status = servers.filter_map(|server| Some((server.get("url")?.as_str()?.to_owned(), self.reported.into()))).collect::<Map<_, _>>();
        let state = [Some(("serverStatus".to_owned(), status.into())), errors.map(|errors| ("error".to_owned(), errors))];
        entry.as_object_mut().into_iter().for_each(|entry| entry.extend(state.iter().flatten().cloned()));
        entry
    }
}

#[async_trait]
impl Host for Folder {
    type Error = RouteError;

    async fn read(&self, path: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(self.files.lock().await.get(path).cloned()) }

    async fn write(&self, changes: &BTreeMap<String, Option<Vec<u8>>>) -> Result<(), RouteError> {
        let mut files = self.files.lock().await;
        files.retain(|path, _| !changes.contains_key(path));
        files.extend(changes.iter().filter_map(|(path, contents)| Some((path.clone(), contents.clone()?))));
        Ok(())
    }

    async fn get(&self, _: &str) -> Result<Vec<u8>, RouteError> {
        let (files, unloadable) = (self.files.lock().await, self.unloadable.lock().await);
        let entries = files.values().map(|contents| self.loaded(contents, &unloadable)).collect::<Result<Vec<_>, _>>()?.concat();
        let sections = entries.into_iter().fold(BTreeMap::<_, Map<_, _>>::new(), |mut sections, (section, name, entry)| {
            sections.entry(section).or_default().insert(name, entry);
            sections
        });
        Ok(serde_json::to_vec(&sections)?)
    }

    async fn check(&self, requests: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> {
        self.checked.fetch_add(requests.len(), Ordering::Relaxed);
        Ok(vec![Ok(self.status); requests.len()])
    }

    async fn peers(&self) -> Result<BTreeSet<SocketAddr>, RouteError> {
        let connected = self.connected.lock().await.clone();
        (!self.hides_connections.load(Ordering::Relaxed)).then_some(connected).ok_or(RouteError::Unanswered { within: Duration::ZERO })
    }

    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(Vec::new()) }
}

fn releasing(backend: Backend) -> Release<'static> {
    let routes = vec![Route { entry_point: PUBLIC, host: Some("orders.example.com"), backends: vec![backend], .. }];
    Release { file: FILE, routes, drain_timeout: Duration::ZERO, .. }
}

async fn unsaved(_: &Switch) -> Result<(), RouteError> { Ok(()) }

async fn timed<T>(work: impl Future<Output = T>) -> (T, Duration) {
    let started = Instant::now();
    (work.await, started.elapsed())
}

fn probed(backend: SocketAddr, expected: Expected) -> Backend {
    let probe = Probe { path: "/ready".to_owned(), interval: Duration::from_secs(5), timeout: Duration::from_secs(2), expected };
    Backend { probe: Some(probe), ..backend.into() }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ENTRY_POINTS]

#[tokio::test]
async fn a_failed_public_switch_never_publishes_a_private_backend() -> Result<(), Box<dyn Error>> {
    let [internal, public, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?, "192.0.2.3:8080".parse()?];
    let route = |host, entry_point, backend: SocketAddr| Route { entry_point, host: Some(host), backends: vec![backend.into()], .. };
    let (shared, restricted, withdrawn) = ("orders.example.com", "admin.example.com", "archive.example.com");
    let serving = Routes::new([route(shared, PRIVATE, internal), route(shared, PUBLIC, public), route(restricted, PRIVATE, internal), route(withdrawn, PUBLIC, public)])?;
    let proxy = Folder::proxy(StatusCode::OK, "UP");
    proxy.install([(FILE, &serving)], LOADS_WITHIN).await?;

    let routes = vec![route(shared, EDGE, next), route(restricted, EDGE, next), route(withdrawn, PRIVATE, next)];
    let release = Release { file: FILE, routes, drain_timeout: Duration::ZERO, interchangeable: &[PUBLIC, EDGE], .. };
    let Switched { switch, .. } = proxy.switch(release, None, LOADS_WITHIN, unsaved).await?;
    proxy.restore(&switch, LOADS_WITHIN).await?;
    let previous = serde_json::to_value(proxy.installed(FILE).await?)?;
    let reached = |host, entry_point| {
        let service = previous.get("routers")?.get(route(host, entry_point, next).name())?.get("service")?.as_str()?;
        previous.get("services")?.get(service)?.pointer("/loadBalancer/servers/0/url")?.as_str().map(str::to_owned)
    };
    assert_eq!(
        [reached(shared, EDGE), reached(restricted, EDGE), reached(restricted, PRIVATE), reached(withdrawn, PRIVATE)],
        [Some(format!("http://{public}")), None, Some(format!("http://{internal}")), None],
        "only the former public service of {shared} can move between public entry points"
    );
    Ok(())
}

#[tokio::test]
async fn a_switch_to_an_entry_point_the_proxy_lacks_returns_to_the_routes_before() -> Result<(), Box<dyn Error>> {
    let [current, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?];
    let proxy = Folder::proxy(StatusCode::OK, "UP");
    proxy.host.unloadable.lock().await.insert(EDGE.name);
    let Switched { switch: first, .. } = proxy.switch(releasing(current.into()), None, LOADS_WITHIN, unsaved).await?;
    let release = releasing(next.into());
    let routes = release.routes.iter().map(|route| Route { entry_point: EDGE, ..route.clone() }).collect();
    let returned = proxy.switch(Release { routes, interchangeable: &[PUBLIC, EDGE], ..release }, Some(&first), LOADS_WITHIN, unsaved).await;
    assert_matches!(returned, Err(SwitchError::Returned { .. }), "{current} still answers at {}", PUBLIC.name);
    assert_eq!(proxy.installed(FILE).await?, Some(first.routes), "the way back names no entry point the proxy lacks");
    Ok(())
}

// --- [RECORD]

#[tokio::test]
async fn a_finished_switch_can_be_taken_back() -> Result<(), Box<dyn Error>> {
    let [current, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?];
    let proxy = Folder::proxy(StatusCode::OK, "UP");
    let Switched { switch: first, .. } = proxy.switch(releasing(current.into()), None, LOADS_WITHIN, unsaved).await?;
    let Switched { switch: second, .. } = proxy.switch(releasing(next.into()), Some(&first), LOADS_WITHIN, unsaved).await?;
    proxy.restore(&second, LOADS_WITHIN).await?;
    assert_eq!(proxy.installed(FILE).await?, Some(first.routes), "{current} serves again once a later step of the release has failed");
    Ok(())
}

#[tokio::test]
async fn a_host_that_restarts_after_a_failed_switch_serves_the_routes_before() -> Result<(), Box<dyn Error>> {
    let [current, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?];
    let proxy = Folder::proxy(StatusCode::OK, "UP");
    let mut saved = None;
    let Switched { switch: first, .. } = proxy.switch(releasing(current.into()), None, LOADS_WITHIN, unsaved).await?;
    proxy.host.unloadable.lock().await.insert("192.0.2.2");
    let save = async |change: &Switch| {
        saved = Some(change.clone());
        Ok::<_, RouteError>(())
    };
    let failed = proxy.switch(releasing(next.into()), Some(&first), LOADS_WITHIN, save).await;
    assert_matches!(failed, Err(SwitchError::Returned { .. }), "{next} does not load");
    let resumed = proxy.resume([saved.as_ref().ok_or("the switch was never saved")?], LOADS_WITHIN).await;
    assert_matches!((resumed, proxy.installed(FILE).await?), (Ok(()), Some(routes)) if routes == first.routes, "what was saved last leads to {current}");
    Ok(())
}

#[tokio::test]
async fn a_switch_whose_old_connections_nobody_counted_is_never_taken_back_by_the_next() -> Result<(), Box<dyn Error>> {
    let [stopped, current, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?, "192.0.2.3:8080".parse()?];
    let proxy = Folder::proxy(StatusCode::SERVICE_UNAVAILABLE, "UP");
    let mut saved = None;
    let Switched { switch: first, .. } = proxy.switch(releasing(stopped.into()), None, LOADS_WITHIN, unsaved).await?;
    proxy.host.hides_connections.store(true, Ordering::Relaxed);
    let save = async |change: &Switch| {
        saved = Some(change.clone());
        Ok::<_, RouteError>(())
    };
    let served = proxy.switch(releasing(current.into()), Some(&first), LOADS_WITHIN, save).await;
    assert_matches!(served, Ok(Switched { drain: Err(_), .. }), "{current} serves, and nobody knows who still uses {stopped}");
    let serving = proxy.installed(FILE).await?;
    proxy.host.hides_connections.store(false, Ordering::Relaxed);
    let refused = proxy.switch(releasing(probed(next, Expected::Success)), saved.as_ref(), LOADS_WITHIN, unsaved).await;
    assert_matches!(refused, Err(SwitchError::Refused(RouteError::Unready(_))), "{next} is not ready");
    assert_eq!(proxy.installed(FILE).await?, serving, "{current} serves on, as {stopped} may be gone");
    Ok(())
}

#[tokio::test]
async fn a_failed_switch_returns_to_routes_that_served_and_not_to_a_file_that_never_did() -> Result<(), Box<dyn Error>> {
    let [current, broken, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?, "192.0.2.3:8080".parse()?];
    let proxy = Folder::proxy(StatusCode::OK, "UP");
    let Switched { switch: first, .. } = proxy.switch(releasing(current.into()), None, LOADS_WITHIN, unsaved).await?;
    proxy.host.unloadable.lock().await.extend(["192.0.2.2", "192.0.2.3"]);
    let unloaded = proxy.install([(FILE, &Routes::new(releasing(broken.into()).routes)?)], LOADS_WITHIN).await;
    assert_matches!(unloaded, Err(RouteError::Unloaded { .. }), "{broken} does not load");
    let failed = proxy.switch(releasing(next.into()), Some(&first), LOADS_WITHIN, unsaved).await;
    assert_matches!(failed, Err(SwitchError::Returned { .. }), "neither does {next}");
    assert_eq!(proxy.installed(FILE).await?, Some(first.routes), "{current} is the last that served");
    Ok(())
}

// --- [HEALTH]

#[tokio::test]
async fn a_backend_that_is_not_ready_stops_a_switch_before_anything_changes() -> Result<(), Box<dyn Error>> {
    let [current, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?];
    let route = |backends| Route { entry_point: PUBLIC, host: Some("orders.example.com"), backends, .. };
    let proxy = Folder::proxy(StatusCode::SERVICE_UNAVAILABLE, "UP");
    let serving = Routes::new([route(vec![current.into()])])?;
    proxy.install([(FILE, &serving)], LOADS_WITHIN).await?;
    let mut is_saved = false;
    let release = Release { file: FILE, routes: vec![route(vec![probed(next, Expected::Answer)])], drain_timeout: Duration::ZERO, .. };
    let save = async |_: &Switch| {
        is_saved = true;
        Ok::<_, RouteError>(())
    };
    let refused = proxy.switch(release, None, LOADS_WITHIN, save).await;
    let request = HealthRequest { endpoint: next.into(), hostname: Some("orders.example.com".to_owned()), path: "/ready".to_owned(), timeout: Duration::from_secs(2) };
    let unready = UnreadyBackend { request, reason: Unreadiness::Status(StatusCode::SERVICE_UNAVAILABLE) };
    assert_matches!(&refused, Err(SwitchError::Refused(RouteError::Unready(backends))) if backends == slice::from_ref(&unready), "{next} answers {}", proxy.host.status);
    assert_eq!((is_saved, proxy.installed(FILE).await?), (false, Some(serving)), "{current} serves on");
    Ok(())
}

#[tokio::test]
async fn a_backend_keeps_the_answer_it_was_verified_with_until_it_is_replaced() -> Result<(), Box<dyn Error>> {
    let [current, next] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?];
    let release = |backend, revision| {
        let routes = vec![Route { entry_point: PUBLIC, backends: vec![probed(backend, Expected::Answer)], .. }];
        Release { file: FILE, routes, drain_timeout: Duration::ZERO, revision: Some(revision), .. }
    };
    let proxy = Folder::proxy(StatusCode::NOT_FOUND, "UP");
    let saved = AtomicUsize::new(0);
    let switch = async |desired: Release<'_>, earlier: Option<&Switch>| {
        let save = async |_: &Switch| {
            saved.fetch_add(1, Ordering::Relaxed);
            Ok::<_, RouteError>(())
        };
        proxy.switch(desired, earlier, LOADS_WITHIN, save).await
    };
    let Switched { switch: first, .. } = switch(release(current, "first"), None).await?;
    let again = switch(Release { verified: Some(&first.routes), ..release(current, "second") }, Some(&first)).await?;
    let counted = || (proxy.host.checked.load(Ordering::Relaxed), saved.load(Ordering::Relaxed));
    assert_eq!((&again.switch, counted()), (&first, (1, 2)), "the same backend is neither asked nor switched again");
    let Switched { switch: replaced, drain } = switch(Release { verified: Some(&first.routes), ..release(next, "third") }, Some(&first)).await?;
    assert_ne!(replaced.routes, first.routes, "{next} takes over from {current}");
    assert_eq!((drain?.idle, counted()), (BTreeSet::from([current]), (2, 4)), "{current} can stop once {next} was asked");
    Ok(())
}

#[test]
fn a_resume_names_the_backend_that_stays_unhealthy_within_its_time() -> Result<(), Box<dyn Error>> {
    const WITHIN: Duration = Duration::from_secs(30);
    let backend = "192.0.2.1:8080".parse::<SocketAddr>()?;
    let routes = Routes::new([Route { entry_point: PUBLIC, backends: vec![probed(backend, Expected::Success)], .. }])?;
    let change = Switch { routes, ..Switch::unrecorded(FILE.to_owned(), Duration::ZERO) };
    let proxy = Folder::proxy(StatusCode::OK, "DOWN");
    let (resumed, took) = paused(timed(proxy.resume([&change], WITHIN)))?;
    let request = HealthRequest { endpoint: backend.into(), hostname: None, path: "/ready".to_owned(), timeout: Duration::from_secs(2) };
    let unready = UnreadyBackend { request, reason: Unreadiness::Reported(Some("DOWN".to_owned())) };
    assert_matches!(&resumed, Err(RouteError::Unready(backends)) if backends == slice::from_ref(&unready), "{backend} stays down");
    assert!(took <= WITHIN + Duration::from_secs(5), "one last request may outlast {WITHIN:?}, and this took {took:?}");
    assert_eq!(proxy.host.checked.load(Ordering::Relaxed), 0, "nobody is asked while Traefik reports a backend down");
    Ok(())
}

// --- [DRAINING]

#[rstest]
#[case::shorter_before(1, 30)]
#[case::longer_before(30, 1)]
fn a_backend_that_leaves_has_the_time_its_own_release_gives_it(#[case] former: u64, #[case] next: u64) -> Result<(), Box<dyn Error>> {
    let [old, new] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?];
    let release = |backend: SocketAddr, seconds| {
        let routes = vec![Route { entry_point: PUBLIC, backends: vec![backend.into()], .. }];
        Release { file: FILE, routes, drain_timeout: Duration::from_secs(seconds), .. }
    };
    let proxy = Folder::proxy(StatusCode::OK, "UP");
    let connect = async |backend| *proxy.host.connected.lock().await = BTreeSet::from([backend]);
    let waited = paused(async {
        let Switched { switch: first, .. } = proxy.switch(release(old, former), None, LOADS_WITHIN, unsaved).await?;
        let mut saved = None;
        let save = async |change: &Switch| {
            saved = Some(change.clone());
            Ok::<_, RouteError>(())
        };
        connect(old).await;
        let (switched, replaced) = timed(proxy.switch(release(new, next), Some(&first), LOADS_WITHIN, save)).await;
        connect(new).await;
        let (restored, returned) = timed(proxy.restore(saved.as_ref().ok_or("the switch was never saved")?, LOADS_WITHIN)).await;
        connect(old).await;
        let (left, withdrawn) = timed(proxy.withdraw([&first], LOADS_WITHIN)).await;
        let held = [switched?.drain?.connected, restored?.drain?.connected, left??.connected];
        Ok::<_, Box<dyn Error>>((held, [replaced, returned, withdrawn].map(|took| took.as_secs())))
    })??;
    assert_eq!(waited, ([old, new, old].map(|backend| BTreeSet::from([backend])), [former, next, former]), "{old} has {former} s and {new} has {next} s");
    Ok(())
}

#[test]
fn an_idle_backend_with_a_long_time_to_drain_holds_up_nobody() -> Result<(), Box<dyn Error>> {
    const SHORT: Duration = Duration::from_secs(1);
    const LONG: Duration = Duration::from_mins(5);
    let [busy, idle] = ["192.0.2.1:8080".parse::<SocketAddr>()?, "192.0.2.2:8080".parse()?];
    let proxy = Folder::proxy(StatusCode::OK, "UP");
    let release = async |file, backend: SocketAddr, drain_timeout| {
        let routes = vec![Route { entry_point: PUBLIC, host: Some(file), backends: vec![backend.into()], .. }];
        proxy.switch(Release { file, routes, drain_timeout, .. }, None, LOADS_WITHIN, unsaved).await
    };
    let (drain, took) = paused(async {
        let serving = [release("orders", busy, SHORT).await?.switch, release("search", idle, LONG).await?.switch];
        proxy.host.connected.lock().await.insert(busy);
        let (withdrawn, took) = timed(proxy.withdraw(&serving, LOADS_WITHIN)).await;
        Ok::<_, Box<dyn Error>>((withdrawn??, took))
    })??;
    assert_eq!((drain.idle, drain.connected), (BTreeSet::from([idle]), BTreeSet::from([busy])));
    assert!((SHORT..LONG).contains(&took), "{busy} has {SHORT:?}, and this took {took:?}");
    Ok(())
}
