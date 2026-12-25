use core::net::SocketAddr;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::thread;

use nonempty_collections::NEBTreeSet;
use zirbana_docker_tests::{docker, named};
use zirbana_reverse_proxy::traefik::proxy::{Drain, HandOverError, Switch};
use zirbana_reverse_proxy::traefik::{Proxy, Routes};
use zirbana_reverse_proxy::{Listener, Route, RouteError};

use crate::proxy::{ADMINISTRATION, Container, DIRECTORY, ENTRY_POINT, Failure, Outcome};

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) const WITHIN: Duration = Duration::from_secs(30);
const HOST: &str = "orders.example.com";

pub(crate) fn routes<'path>(paths: impl IntoIterator<Item = (Option<&'path str>, SocketAddr)>) -> Result<Routes, RouteError> {
    let paths = paths.into_iter().map(|(path, backend)| (path, NEBTreeSet::new(backend))).collect::<Vec<_>>();
    Routes::new(paths.iter().map(|(path, backends)| Route { host: HOST, path: *path, listener: Listener::Http { entry_point: ENTRY_POINT }, backends, response_timeout: None }))
}

fn backend(name: &str, beside: &Container) -> Outcome<SocketAddr> {
    let answer = format!("while read -r line && [ ${{#line}} -gt 1 ]; do :; done; printf 'HTTP/1.1 200 OK\\r\\ncontent-length: {}\\r\\nconnection: close\\r\\n\\r\\n{name}'", name.len());
    let container = named("zirbana-reverse-proxy-backend")?;
    docker(&["run", "--detach", "--name", &container, "--network", &beside.name, "--entrypoint", "nc", &beside.image, "-lk", "-p", "8080", "-e", "sh", "-c", &answer], "")?;
    let address = docker(&["inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &container], "")?;
    Ok(format!("{address}:8080").parse()?)
}

fn asked(proxy: &str) -> io::Result<String> {
    let mut stream = TcpStream::connect(proxy)?;
    write!(stream, "GET / HTTP/1.1\r\nhost: {HOST}\r\nconnection: close\r\n\r\n")?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer.lines().last().unwrap_or_default().to_owned())
}

fn constant_traffic(address: &str) -> (Arc<AtomicBool>, thread::JoinHandle<Vec<String>>) {
    let (is_over, address) = (Arc::new(AtomicBool::new(false)), address.to_owned());
    let ends = Arc::clone(&is_over);
    let sent = thread::spawn(move || {
        let mut answers = Vec::new();
        while !ends.load(Ordering::Relaxed) {
            answers.push(asked(&address).unwrap_or_else(|error| error.to_string()));
        }
        answers
    });
    (is_over, sent)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn traffic_moves_to_new_backends_and_back_without_a_lost_request() -> Outcome {
    let host = Container::start()?;
    let address = docker(&["port", &host.name, "80/tcp"], "")?;
    let (old, new) = (backend("old", &host)?, backend("new", &host)?);
    let proxy = Proxy { host, administration: ADMINISTRATION, directory: DIRECTORY.to_owned() };
    let (first, second) = (routes([(None, old)])?, routes([(None, new), (Some("/files"), new)])?);
    let opening = proxy.prepare("orders", &first, &proxy.loaded().await?, None).await?;
    assert_eq!(opening, Switch { file: "orders".to_owned(), previous: Routes::default(), retired: BTreeSet::new() });
    proxy.switch(&opening, &first, WITHIN).await?;
    assert_eq!(asked(&address)?, "old");

    let (is_over, traffic) = constant_traffic(&address);
    let change: Switch = serde_path_to_error::deserialize(serde_json::to_value(proxy.prepare("orders", &second, &proxy.loaded().await?, None).await?)?)?;
    assert_eq!((&change.previous, &change.retired), (&first, &BTreeSet::from([old])));
    let loaded = proxy.switch(&change, &second, WITHIN).await?;
    assert_eq!(asked(&address)?, "new", "a finished switch serves the new backend alone");
    assert_eq!(proxy.drain(&change.retired, &loaded, WITHIN).await?, Drain { routed: BTreeSet::new(), connected: BTreeSet::new() }, "nothing is left at the old backend");
    proxy.restore(&change, WITHIN).await?;
    assert_eq!(asked(&address)?, "old", "a restored proxy serves what it served before");
    is_over.store(true, Ordering::Relaxed);
    let answers = traffic.join().map_err(|_| "the client stopped")?;
    assert!(answers.len() > 10 && answers.iter().all(|answer| ["old", "new"].contains(&answer.as_str())), "requests were lost: {:?}", answers.iter().collect::<BTreeSet<_>>());

    let mut broken = second.clone();
    broken.routers.values_mut().for_each(|router| router.rule = "Host(".to_owned());
    let refused = proxy.switch(&proxy.prepare("orders", &broken, &proxy.loaded().await?, None).await?, &broken, Duration::from_secs(2)).await;
    assert!(matches!(refused, Err(Failure::Route(RouteError::Unloaded { .. }))), "a rule Traefik refuses is not loaded");
    proxy.restore(&change, WITHIN).await?;
    assert_eq!(asked(&address)?, "old");
    proxy.host.exec("rm \"$(command -v awk)\"", "")?;
    let moving = proxy.prepare("orders", &second, &proxy.loaded().await?, None).await?;
    let uncounted = proxy.hand_over(&moving, &second, WITHIN, Duration::from_secs(1)).await;
    assert!(matches!(uncounted, Err(HandOverError::Unobserved(_))) && asked(&address)? == "new", "connections nobody could count are not a passed deadline: {uncounted:?}");
    let nothing = Routes::default();
    proxy.switch(&proxy.prepare("orders", &nothing, &proxy.loaded().await?, None).await?, &nothing, WITHIN).await?;
    assert_eq!((proxy.installed("orders").await?, asked(&address)?.contains("404")), (None, true), "no routes leave no file");
    Ok(())
}
