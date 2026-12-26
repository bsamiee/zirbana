use core::{assert_matches, error::Error, iter, time::Duration};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::{net::TcpStream, sync::Arc};

use rstest::rstest;
use serde_json::Value;
use zirbana_faults::{Fault, sweep};
use zirbana_reverse_proxy::RouteError;
use zirbana_reverse_proxy::traefik::proxy::{Drain, HandOverError, Switch};
use zirbana_reverse_proxy::traefik::{Host, Proxy, Routes};

use crate::fixtures::{Container, DIRECTORY, Failure, WITHIN, get_backend, read_backend, routes_to, start_proxy_with_backends};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "orders.example.com";
const FILE: &str = "orders";
const DRAINED: Drain = Drain { routed: BTreeSet::new(), connected: BTreeSet::new() };

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_hand_over_cut_at_any_step_is_finished_by_the_next_without_a_lost_request(#[values(Fault::KilledAfter, Fault::Unanswered)] fault: Fault) -> Result<(), Box<dyn Error>> {
    let (proxy, address, [old, new, ..]) = start_proxy_with_backends().await?;
    let (first, second) = (routes_to([(HOST, "/", old)])?, routes_to([(HOST, "/", new)])?);
    proxy.install(FILE, &first, WITHIN).await?;
    let (client, (ends, ended)) = (address.clone(), mpsc::channel::<()>());
    let traffic = thread::spawn(move || {
        let answers = iter::repeat_with(|| get_backend(&client, HOST, "/").map_err(|error| error.to_string()));
        answers.take_while(|_| ended.try_recv() == Err(TryRecvError::Empty)).collect::<BTreeSet<_>>()
    });
    let swept = sweep(fault, 1, async |line| -> Result<(), Box<dyn Error>> {
        let cut = Proxy { host: Container { line: Some(Arc::clone(line)), ..proxy.host.clone() }, ..proxy.clone() };
        let mut stored = Value::Null;
        let release = async {
            let change = cut.prepare(FILE, &second, &cut.loaded().await?, None).await?;
            stored = serde_json::to_value(&change)?;
            Ok::<_, Box<dyn Error>>(cut.hand_over(&change, &second, WITHIN, WITHIN).await?)
        };
        drop(line.until_killed(release).await);
        let unfinished: Option<Switch> = serde_path_to_error::deserialize(stored)?;
        let resumed = proxy.prepare(FILE, &second, &proxy.loaded().await?, unfinished.as_ref()).await?;
        assert_eq!(resumed, Switch { file: FILE.to_owned(), previous: first.clone(), retired: BTreeSet::from([old]) }, "{line}");
        assert_eq!((proxy.hand_over(&resumed, &second, WITHIN, WITHIN).await?, get_backend(&address, HOST, "/")?), (DRAINED, Some(new)), "{line}");
        proxy.restore(&resumed, WITHIN).await?;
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
    let (proxy, address, [old, new, ..]) = start_proxy_with_backends().await?;
    let (first, second, neighbor) = (routes_to([(HOST, "/", old)])?, routes_to([(HOST, "/", new)])?, format!("{DIRECTORY}/neighbor.toml"));
    proxy.install(FILE, &first, WITHIN).await?;
    let mut broken = second.clone();
    broken.routers.values_mut().for_each(|router| router.rule = "Host(".to_owned());
    let router = broken.routers.keys().next().ok_or("the routes hold no router")?;
    for (stated, beside, invalid) in [(&broken, None, router), (&second, Some(b"[".as_slice()), &neighbor)] {
        proxy.host.write(&neighbor, beside).await?;
        let refused = proxy.hand_over(&proxy.prepare(FILE, stated, &proxy.loaded().await?, None).await?, stated, Duration::from_secs(5), WITHIN).await;
        assert_matches!(&refused, Err(HandOverError::Returned { failure: Failure::Route(RouteError::Unloaded { reasons, .. }), drain: Ok(_) }) if reasons.concat().contains(invalid), "{invalid}");
        assert_eq!(get_backend(&address, HOST, "/")?, Some(old), "beside the invalid {invalid}");
    }
    proxy.host.write(&neighbor, None).await?;
    proxy.host.exec("rm \"$(command -v awk)\"", "").await?;
    let uncounted = proxy.hand_over(&proxy.prepare(FILE, &second, &proxy.loaded().await?, None).await?, &second, WITHIN, Duration::from_secs(1)).await;
    assert_matches!(uncounted, Err(HandOverError::Unobserved(_)), "connections nobody could count are not a passed deadline");
    let nothing = Routes::default();
    proxy.install(FILE, &nothing, WITHIN).await?;
    assert_eq!((proxy.installed(FILE).await?, get_backend(&address, HOST, "/")?), (None, None), "no routes leave no file");
    Ok(())
}

#[tokio::test]
async fn the_last_file_to_leave_a_backend_waits_for_an_upload_past_the_read_limit_of_its_entry_point() -> Result<(), Box<dyn Error>> {
    let (proxy, address, [shared, next, ..]) = start_proxy_with_backends().await?;
    proxy.install(FILE, &routes_to([(HOST, "/", shared)])?, WITHIN).await?;
    proxy.install("search", &routes_to([(HOST, "/search", shared)])?, WITHIN).await?;
    let mut upload = TcpStream::connect(&address)?;
    write!(upload, "POST / HTTP/1.1\r\nhost: {HOST}\r\ncontent-length: 1\r\nexpect: 100-continue\r\nconnection: close\r\n\r\n")?;
    upload.read_exact(&mut [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()])?;

    let (orders, search) = (routes_to([(HOST, "/", next)])?, routes_to([(HOST, "/search", next)])?);
    let loaded = proxy.loaded().await?;
    let (leaving, last) = (proxy.prepare(FILE, &orders, &loaded, None).await?, proxy.prepare("search", &search, &loaded, None).await?);
    assert_eq!(proxy.hand_over(&leaving, &orders, WITHIN, Duration::ZERO).await?, Drain { routed: BTreeSet::from([shared]), ..DRAINED }, "the other file sends to it");
    assert_eq!(proxy.hand_over(&last, &search, WITHIN, Duration::ZERO).await?, Drain { connected: BTreeSet::from([shared]), ..DRAINED }, "the upload is open");

    assert_eq!(TcpStream::connect(&address)?.read(&mut [0])?, 0, "a connection opened after the upload reached the limit");
    writeln!(upload)?;
    assert_eq!((read_backend(upload)?, proxy.drain(&last.retired, &proxy.loaded().await?, WITHIN).await?), (Some(shared), DRAINED), "the upload ends at its backend, and nothing is left");
    Ok(())
}
