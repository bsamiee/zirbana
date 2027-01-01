use core::{assert_matches, cell::RefCell, error::Error, iter, net::SocketAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;

use tokio::time::{sleep, timeout};
use zirbana_docker_tests::docker;
use zirbana_faults::Fault;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Tls};
use zirbana_reverse_proxy::traefik::{Backend, Check, Endpoint, Expected, Failure, Http, LoadedConfiguration, Probe, Proxies, Proxy, Revision, Route, RouteError, RouteState, Routes, SwitchError};

use super::fixtures::{
    DIRECTORY, HTTP, Interruptible, WITHIN, connect, create_network, get_backend, grouped, interrupted, read_backend, route_to, start_backends, start_proxy_with_backends, start_published_proxy,
};

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = "orders.example.com";
const FILE: &str = "orders";
const SEARCH: &str = "search";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn switch(
    proxies: &Proxies<'_, String, Interruptible>,
    file: &str,
    routes: Vec<Route>,
    stored: &RefCell<BTreeMap<String, RouteState<String>>>,
) -> Result<BTreeMap<String, RouteState<String>>, SwitchError<String>> {
    let routes = Routes::new(routes).map_err(|refused| SwitchError::Refused(Failure::Proxies(BTreeMap::from([(file.to_owned(), refused)]))))?;
    let earlier = stored.borrow().clone();
    let save = async |states: &BTreeMap<String, RouteState<String>>| -> io::Result<()> {
        let decoded = serde_path_to_error::deserialize::<_, BTreeMap<_, _>>(serde_json::to_value(states)?).map_err(io::Error::other)?;
        stored.borrow_mut().extend(decoded);
        Ok(())
    };
    proxies.switch(|_| BTreeMap::from([(file.to_owned(), routes.clone())]), &earlier, save).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_switch_killed_between_two_proxies_is_finished_by_the_next_without_a_lost_request() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let (_, [old, new, ..]) = start_backends(&network)?;
    let ((east, east_address), (west, west_address)) = (start_published_proxy(&engine, &network).await?, start_published_proxy(&engine, &network).await?);
    let addresses = [east_address, west_address];
    let answers = || addresses.each_ref().map(|address| get_backend(address, HOST, "/").map_err(|error| error.to_string()));
    let (stored, first_write) = (RefCell::default(), Fault::CrashAfter.at(2));
    let killed = grouped([("east", interrupted(&east, &first_write)), ("west", interrupted(&west, &first_write))]);
    let proxies = grouped([("east", east), ("west", west)]);
    switch(&proxies, FILE, vec![route_to(HOST, "/", old)], &stored).await?;

    let (visited, (ends, ended)) = (addresses.clone(), mpsc::channel::<()>());
    let traffic = thread::spawn(move || {
        let requests = iter::repeat(visited).take_while(|_| ended.try_recv() == Err(TryRecvError::Empty)).flatten();
        requests.map(|address| get_backend(&address, HOST, "/").map_err(|error| error.to_string())).collect::<BTreeSet<_>>()
    });
    assert_matches!(first_write.run(switch(&killed, FILE, vec![route_to(HOST, "/", new)], &stored)).await, None, "killed once the first proxy has the file");
    let switched = switch(&proxies, FILE, vec![route_to(HOST, "/", new)], &stored).await?;
    assert_eq!(answers(), [Ok(Some(new)), Ok(Some(new))]);
    proxies.restore(&switched, async |_| Ok(())).await?;
    assert_eq!(answers(), [Ok(Some(old)), Ok(Some(old))], "taken back");
    drop(ends);
    let answers = traffic.join().map_err(|_| "the client stopped")?;
    assert_eq!(answers, BTreeSet::from([old, new].map(|backend| Ok(Some(backend)))), "each request is answered by a backend");
    Ok(())
}

#[tokio::test]
async fn a_backend_that_is_gone_costs_no_visitor_an_answer_and_comes_back_without_another_switch() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let (container, [gone, other, ..]) = start_backends(&network)?;
    let (proxy, address) = start_published_proxy(&engine, &network).await?;
    let (proxies, stored) = (grouped([("web", proxy)]), RefCell::default());
    let probe = Probe { check: Check::Http { path: "/".to_owned(), expected: Expected::Success }, interval: Duration::from_secs(2), timeout: Duration::from_secs(1) };
    let backends = BTreeSet::from([gone, other].map(|backend| Backend { endpoint: backend.into(), probe: Some(probe.clone()), .. }));
    let release = |response_timeout| {
        let revisions = BTreeMap::from([("v1".to_owned(), Revision { backends: backends.clone(), .. })]);
        vec![Route { entry_point: HTTP.into(), http: Some(Http { host: Some(HOST.to_owned()), response_timeout, .. }), revisions }]
    };
    let answers = || iter::repeat_with(|| get_backend(&address, HOST, "/")).take(8).collect::<io::Result<Vec<_>>>();
    switch(&proxies, FILE, release(None), &stored).await?;
    docker(&["exec", &container, "pkill", "-f", &format!("nc -lk -p {}", gone.port())], "")?;
    switch(&proxies, SEARCH, vec![route_to("search.example.com", "/", other)], &stored).await?;
    assert_eq!(answers()?, [Some(other); 8], "after a change of another file Traefik takes {gone} for up, and goes on to the next one");
    switch(&proxies, FILE, release(Some(WITHIN)), &stored).await?;
    assert_eq!(answers()?, [Some(other); 8], "after a change of its own file");

    docker(&["exec", "--detach", &container, "sh", "-c", &format!(r#"exec nc -lk -p {} -e sh -c "$ANSWER" sh {gone}"#, gone.port())], "")?;
    let returning = async {
        while get_backend(&address, HOST, "/")? != Some(gone) {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, io::Error>(())
    };
    timeout(WITHIN, returning).await??;
    Ok(())
}

#[tokio::test]
async fn routes_traefik_refuses_leave_the_former_backend_at_the_entry_points_it_still_has() -> Result<(), Box<dyn Error>> {
    const SECURE: EntryPoint<'static> = EntryPoint { name: "websecure", port: 443, tls: Tls::Terminated, .. };
    let engine = connect()?;
    let (proxies, address, [old, new, ..]) = start_proxy_with_backends(&engine).await?;
    let proxies = Proxies { loads_within: Duration::from_secs(5), interchangeable: &[HTTP.name, SECURE.name], ..proxies };
    let secured = |path, backend| Route { entry_point: SECURE.into(), ..route_to(HOST, path, backend) };
    let serving = BTreeMap::from([("web".to_owned(), Routes::new([secured("/", old)])?)]);
    let stored = RefCell::new(BTreeMap::from([(FILE.to_owned(), RouteState { serving, ..RouteState::default() })]));
    let refused = switch(&proxies, FILE, vec![route_to(HOST, "/", new), secured("/admin", new)], &stored).await;
    assert_matches!(refused, Err(SwitchError::Returned { failure: Failure::Proxies(_), unsaved: None }), "the proxy has no {}", SECURE.name);
    assert_eq!(get_backend(&address, HOST, "/")?, Some(old), "visitors of {} come to the entry point that is left", SECURE.name);

    let proxy = proxies.members.get("web").ok_or("web")?;
    proxy.host.exec(&format!("printf '[' > {DIRECTORY}/neighbor.toml"))?;
    let blocked = switch(&proxies, FILE, vec![route_to(HOST, "/", new)], &stored).await;
    let Err(SwitchError::Returned { failure: Failure::Proxies(failures), .. }) = blocked else { return Err(format!("beside an invalid file: {blocked:?}").into()) };
    assert_matches!(failures.get("web"), Some(RouteError::Unloaded { reasons, .. }) if !reasons.is_empty());
    assert_eq!(get_backend(&address, HOST, "/")?, Some(old), "beside an invalid file");
    proxy.host.exec(&format!("rm {DIRECTORY}/neighbor.toml"))?;

    switch(&proxies, FILE, Vec::new(), &stored).await?;
    assert_eq!((proxy.is_installed(FILE, &Routes::default()).await?, get_backend(&address, HOST, "/")?), (true, None), "no routes leave no file");
    Ok(())
}

#[tokio::test]
async fn a_failed_switch_tells_a_proxy_that_does_not_run_from_one_whose_next_backend_gives_no_answer() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let (_, [backend, ..]) = start_backends(&network)?;
    let ((east, _), (west, _)) = (start_published_proxy(&engine, &network).await?, start_published_proxy(&engine, &network).await?);
    let members = [("east", east), ("west", west)].map(|(name, proxy)| (name.to_owned(), Proxy { host: proxy.host.container, directory: proxy.directory, .. }));
    let proxies = Proxies { members: BTreeMap::from(members.clone()), loads_within: Duration::from_secs(2), .. };
    let outages = async |port: u16| -> Result<BTreeMap<String, bool>, Box<dyn Error>> {
        let check = Check::Http { path: "/".to_owned(), expected: Expected::Success };
        let next = Backend { endpoint: SocketAddr::new(backend.ip(), port).into(), probe: Some(Probe { check, interval: WITHIN, timeout: Duration::from_secs(1) }), .. };
        let revisions = BTreeMap::from([("v1".to_owned(), Revision { backends: [next].into(), .. })]);
        let routes = Routes::new([Route { revisions, ..route_to(HOST, "/", backend) }])?;
        let switched = proxies.switch(|_| BTreeMap::from([(FILE.to_owned(), routes.clone())]), &BTreeMap::new(), async |_| Ok(())).await;
        let refused = switched.err().ok_or("every proxy took the routes")?;
        Ok(proxies.outages(refused.failure()).await.into_iter().map(|(name, outage)| (name, outage.is_ok())).collect())
    };
    assert_eq!(outages(1).await?, BTreeMap::new(), "both proxies run, and nobody listens at the backend");
    let [_, (stopped, proxy)] = &members;
    docker(&["stop", &proxy.host.id], "")?;
    assert_eq!(outages(backend.port()).await?, BTreeMap::from([(stopped.clone(), true)]), "Docker says that it does not run");
    Ok(())
}

#[tokio::test]
async fn an_upload_ends_at_its_backend_after_the_last_route_has_left_it() -> Result<(), Box<dyn Error>> {
    let engine = connect()?;
    let (proxies, address, [shared, next, ..]) = start_proxy_with_backends(&engine).await?;
    let stored = RefCell::default();
    for (file, path) in [(FILE, "/"), (SEARCH, "/search")] {
        switch(&proxies, file, vec![route_to(HOST, path, shared)], &stored).await?;
    }
    let mut upload = TcpStream::connect(&address)?;
    write!(upload, "POST / HTTP/1.1\r\nhost: {HOST}\r\ncontent-length: 1\r\nexpect: 100-continue\r\nconnection: close\r\n\r\n")?;
    upload.read_exact(&mut [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()])?;

    let routed = async || -> Result<BTreeSet<Endpoint>, Box<dyn Error>> { Ok(proxies.each(async |_, proxy| proxy.loaded().await).await.0.values().flat_map(LoadedConfiguration::endpoints).collect()) };
    let ends = |backends: &[SocketAddr]| backends.iter().copied().map(Endpoint::from).collect::<BTreeSet<_>>();
    switch(&proxies, FILE, vec![route_to(HOST, "/", next)], &stored).await?;
    assert_eq!(routed().await?, ends(&[shared, next]), "the other file still leads to it");
    switch(&proxies, SEARCH, vec![route_to(HOST, "/search", next)], &stored).await?;
    assert_eq!(routed().await?, ends(&[next]));

    assert_eq!(TcpStream::connect(&address)?.read(&mut [0])?, 0, "a connection opened after the upload reached the read limit of the entry point");
    writeln!(upload)?;
    assert_eq!(read_backend(upload)?, Some(shared), "the upload ends where it began");
    Ok(())
}
