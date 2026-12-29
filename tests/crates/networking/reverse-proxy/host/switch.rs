use core::{assert_matches, error::Error, iter, net::SocketAddr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;

use rstest::rstest;
use zirbana_faults::{Fault, sweep};
use zirbana_reverse_proxy::traefik::startup::EntryPoint;
use zirbana_reverse_proxy::traefik::{Drain, Host, Previous, Release, Route, RouteError, Routes, Switch, SwitchError, Switched};

use super::fixtures::{DIRECTORY, WITHIN, connect, get_backend, interrupted, read_backend, route_to, start_proxy_with_backends};

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = "orders.example.com";
const FILE: &str = "orders";

// --- [FIXTURES] ------------------------------------------------------------------------

fn release<'route>(file: &'route str, path: &'route str, backend: SocketAddr) -> Release<'route> { Release { file, routes: vec![route_to(HOST, path, backend)], drain_timeout: WITHIN, .. } }

async fn unsaved(_: &Switch) -> Result<(), RouteError> { Ok(()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_switch_cut_at_any_step_is_finished_by_the_next_without_a_lost_request(#[values(Fault::KilledAfter, Fault::Unanswered)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let engine = connect()?;
    let (proxy, address, [old, new, ..]) = start_proxy_with_backends(&engine).await?;
    let [first, second] = [old, new].map(|backend| Routes::new([route_to(HOST, "/", backend)]));
    let (first, second) = (first?, second?);
    proxy.install([(FILE, &first)], WITHIN).await?;
    let (client, (ends, ended)) = (address.clone(), mpsc::channel::<()>());
    let traffic = thread::spawn(move || {
        let answers = iter::repeat_with(|| get_backend(&client, HOST, "/").map_err(|error| error.to_string()));
        answers.take_while(|_| ended.try_recv() == Err(TryRecvError::Empty)).collect::<BTreeSet<_>>()
    });
    let swept = sweep(fault, 1, async |line| -> Result<(), Box<dyn Error>> {
        let mut stored = None;
        let store = async |change: &Switch| {
            stored = Some(serde_json::to_value(change)?);
            Ok::<_, RouteError>(())
        };
        drop(line.until_killed(interrupted(&proxy, line).switch(release(FILE, "/", new), None, WITHIN, store)).await);
        let recorded = stored.map(serde_path_to_error::deserialize::<_, Switch>).transpose()?;
        let Switched { switch, drain } = proxy.switch(release(FILE, "/", new), recorded.as_ref(), WITHIN, unsaved).await?;
        let previous = Some(Previous { routes: first.clone(), drain_timeout: WITHIN });
        assert_eq!(switch, Switch { routes: second.clone(), previous, ..Switch::unrecorded(FILE.to_owned(), WITHIN) }, "{line}");
        let Drain { connected, routed, .. } = drain?;
        assert_eq!((connected, routed, get_backend(&address, HOST, "/")?), (BTreeSet::new(), BTreeSet::new(), Some(new)), "{line}");
        proxy.restore(&switch, WITHIN).await?;
        assert_eq!(get_backend(&address, HOST, "/")?, Some(old), "{line}, then restored");
        Ok(())
    });
    swept.await.map_err(|broken| broken.to_string())?;
    drop(ends);
    let answers = traffic.join().map_err(|_| "the client stopped")?;
    assert_eq!(answers, BTreeSet::from([old, new].map(|backend| Ok(Some(backend)))), "each request is answered by a backend");
    Ok(())
}

#[tokio::test]
async fn routes_traefik_refuses_leave_the_previous_ones_serving_and_name_what_is_invalid() -> Result<(), Box<dyn Error>> {
    const ABSENT: EntryPoint<'static> = EntryPoint { name: "absent", port: 81, .. };
    let engine = connect()?;
    let (proxy, address, [old, new, ..]) = start_proxy_with_backends(&engine).await?;
    let neighbor = format!("{DIRECTORY}/neighbor.toml");
    proxy.install([(FILE, &Routes::new([route_to(HOST, "/", old)])?)], WITHIN).await?;
    let misplaced = Route { entry_point: ABSENT, ..route_to(HOST, "/", new) };
    for (route, beside, invalid) in [(misplaced, None, ABSENT.name), (route_to(HOST, "/", new), Some(b"[".to_vec()), neighbor.as_str())] {
        proxy.host.write(&BTreeMap::from([(neighbor.clone(), beside)])).await?;
        let refused = proxy.switch(Release { routes: vec![route], ..release(FILE, "/", new) }, None, Duration::from_secs(5), unsaved).await;
        assert_matches!(&refused, Err(SwitchError::Returned { failure: RouteError::Unloaded { reasons, .. }, drain: Ok(_) }) if reasons.concat().contains(invalid), "{invalid}");
        assert_eq!(get_backend(&address, HOST, "/")?, Some(old), "beside the invalid {invalid}");
    }
    proxy.host.write(&BTreeMap::from([(neighbor, None)])).await?;
    proxy.host.exec("rm \"$(command -v sed)\"")?;
    let uncounted = proxy.switch(Release { drain_timeout: Duration::from_secs(1), ..release(FILE, "/", new) }, None, WITHIN, unsaved).await;
    assert_matches!(uncounted, Ok(Switched { drain: Err(_), .. }), "connections nobody could count are not a passed deadline");
    proxy.install([(FILE, &Routes::default())], WITHIN).await?;
    assert_eq!((proxy.installed(FILE).await?, get_backend(&address, HOST, "/")?), (None, None), "no routes leave no file");
    Ok(())
}

#[tokio::test]
async fn the_last_file_to_leave_a_backend_waits_for_an_upload_past_the_read_limit_of_its_entry_point() -> Result<(), Box<dyn Error>> {
    const SEARCH: &str = "search";
    let engine = connect()?;
    let (proxy, address, [shared, next, ..]) = start_proxy_with_backends(&engine).await?;
    let [orders, search] = [("/", shared), ("/search", shared)].map(|(path, backend)| Routes::new([route_to(HOST, path, backend)]));
    proxy.install([(FILE, &orders?), (SEARCH, &search?)], WITHIN).await?;
    let mut upload = TcpStream::connect(&address)?;
    write!(upload, "POST / HTTP/1.1\r\nhost: {HOST}\r\ncontent-length: 1\r\nexpect: 100-continue\r\nconnection: close\r\n\r\n")?;
    upload.read_exact(&mut [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()])?;

    let retired = BTreeSet::from([shared]);
    let leaving = proxy.switch(Release { drain_timeout: Duration::ZERO, ..release(FILE, "/", next) }, None, WITHIN, unsaved).await?;
    assert_eq!(leaving.drain?, Drain { routed: retired.clone(), ..Drain::default() }, "the other file sends to it");
    let last = proxy.switch(Release { drain_timeout: Duration::ZERO, ..release(SEARCH, "/search", next) }, None, WITHIN, unsaved).await?;
    assert_eq!(last.drain?, Drain { connected: retired.clone(), ..Drain::default() }, "the upload is open");

    assert_eq!(TcpStream::connect(&address)?.read(&mut [0])?, 0, "a connection opened after the upload reached the limit");
    writeln!(upload)?;
    let ended = (read_backend(upload)?, proxy.drain(&BTreeMap::from([(shared, WITHIN)])).await?);
    assert_eq!(ended, (Some(shared), Drain { idle: retired, ..Drain::default() }), "the upload ends at its backend, and nothing is left");
    Ok(())
}
