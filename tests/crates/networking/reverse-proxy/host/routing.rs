use core::net::{Ipv4Addr, SocketAddr};
use core::{error::Error, num::NonZero, time::Duration};
use std::collections::BTreeMap;
use std::io;

use http::StatusCode;
use itertools::Itertools;
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;
use tonic::transport::{Server, server::TcpIncoming};
use tonic_health::{ServingStatus, server::health_reporter};
use zirbana_docker::Namespace;
use zirbana_docker_tests::image;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::{Connection, HealthRequest, Host, HttpBackend, HttpRoute, Probe, Protocol, Question, Revision, Route, Routes, TcpBackend, TcpRoute};

use super::fixtures::{CALLS, HTTP, WITHIN, connect, create_network, exchange, get_backend, route_to, start_backends, start_container, start_proxy_with_backends, start_published_proxy};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn requests_match_their_host_and_path_and_cannot_reach_administration() -> Result<(), Box<dyn Error>> {
    let engine = connect()?;
    let network = create_network()?;
    let (_, [any, archive, shop, cafe, files, braces]) = start_backends(&network)?;
    let (proxy, address) = start_published_proxy(&engine, &network).await?;
    let routes = [
        ("*.example.com", "/", any),
        ("*.example.com", "/orders/archive", archive),
        ("a.example.com", "/", shop),
        ("a.example.com", "/caf%C3%A9", cafe),
        ("a.example.com", "/files/", files),
        ("a.example.com", "/api{{v1}}", braces),
    ];
    let routes = Routes::new(routes.map(|(host, path, backend)| route_to(host, path, backend)))?;
    proxy.install([("shop", &routes)], WITHIN).await?;
    let requests = [
        ("A.Example.com", "/", Some(shop)),
        ("a.example.com", "/orders/archive", Some(shop)),
        ("b.example.com", "/orders/archive/2026?page=2", Some(archive)),
        ("b.example.com", "/orders/archives", Some(any)),
        ("c.b.example.com", "/", None),
        ("example.com", "/", None),
        ("a.example.com", "/caf%c3%a9/menu", Some(cafe)),
        ("a.example.com", "/files", Some(shop)),
        ("a.example.com", "/files/2026", Some(files)),
        ("a.example.com", "/api{{v1}}/orders", Some(braces)),
    ];
    let reached = requests.iter().map(|&(host, path, _)| Ok((host, path, get_backend(&address, host, path)?))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(reached, requests, "responses through proxy {address}");
    let listens = |port: u16| proxy.host.exec(&format!("nc -z -w 3 {} {port}", proxy.host.address)).is_ok();
    assert_eq!((listens(80), listens(proxy.administration.port.get())), (true, false), "the network reaches the entry point alone");
    Ok(())
}

#[tokio::test]
async fn a_backend_is_reached_by_the_name_docker_gives_its_container() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let (container, [backend, ..]) = start_backends(&network)?;
    let (proxy, address) = start_published_proxy(&engine, &network).await?;
    let running = engine.container(&container).await?.ok_or("the backend is gone")?;
    let endpoint = Container::endpoint(&running, &network, NonZero::new(backend.port()).ok_or("no port")?).ok_or("no name in its network")?;
    let route = HttpRoute { entry_point: HTTP, revisions: BTreeMap::from([("v1", Revision { backends: vec![HttpBackend { endpoint, .. }], .. })]), .. };
    proxy.install([("shop", &Routes::new([route.into()])?)], WITHIN).await?;
    assert_eq!(get_backend(&address, "any.example.com", "/")?, Some(backend));
    Ok(())
}

#[tokio::test]
async fn requests_and_connections_follow_the_weights_and_a_route_without_a_backend_stays() -> Result<(), Box<dyn Error>> {
    const REQUEST: &str = r"GET / HTTP/1.1\r\nhost: any\r\nconnection: close\r\n\r\n";
    let engine = connect()?;
    let (proxies, _, [stable, candidate, ..]) = start_proxy_with_backends(&engine).await?;
    let proxy = proxies.members.get("web").ok_or("web")?;
    let sent = |port: u16, count: usize| proxy.host.exec(&format!("for request in $(seq {count}); do {}; echo; done", exchange("127.0.0.1", port, REQUEST)));
    let route = |weights: &[(&'static str, u32, SocketAddr)]| -> [Route<'static>; 2] {
        let weight = |weight: u32| NonZero::new(weight).unwrap_or(NonZero::<u32>::MIN);
        let probe = || Some(Probe { check: Connection, interval: Duration::from_secs(5), timeout: Duration::from_secs(2) });
        let http = weights.iter().map(|&(revision, share, backend)| (revision, Revision { weight: weight(share), backends: vec![HttpBackend { endpoint: backend.into(), .. }] }));
        let tcp = weights.iter().map(|&(revision, share, backend)| (revision, Revision { weight: weight(share), backends: vec![TcpBackend { endpoint: backend.into(), probe: probe() }] }));
        [HttpRoute { entry_point: HTTP, revisions: http.collect(), .. }.into(), TcpRoute { entry_point: CALLS, revisions: tcp.collect() }.into()]
    };
    let switched = async |weights: &[(&'static str, u32, SocketAddr)]| proxies.switch(|_| BTreeMap::from([("shop".to_owned(), route(weights).into())]), &BTreeMap::new(), async |_| Ok(())).await;

    switched(&[("v1", 3, stable), ("v2", 1, candidate)]).await?;
    for entry_point in [HTTP, CALLS] {
        let answers = sent(entry_point.port, 8)?;
        let counts = answers.lines().filter_map(|line| line.parse::<SocketAddr>().ok()).counts();
        assert_eq!(counts, [(stable, 6), (candidate, 2)].into(), "through {}", entry_point.name);
    }
    switched(&[]).await?;
    let unserved = [sent(HTTP.port, 1)?, sent(CALLS.port, 1)?];
    assert_eq!(unserved.each_ref().map(|answer| answer.lines().next().unwrap_or_default().trim_end()), ["HTTP/1.1 503 Service Unavailable", ""], "the routes stay without a backend");
    Ok(())
}

#[tokio::test]
async fn a_host_asks_each_backend_in_its_own_protocol() -> Result<(), Box<dyn Error>> {
    const SERVICE: &str = "orders.v1.Orders";
    let engine = connect()?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let backend = listener.local_addr()?;
    let (reporter, health) = health_reporter();
    reporter.set_service_status(SERVICE, ServingStatus::Serving).await;
    reporter.set_service_status("orders.v1.Archive", ServingStatus::NotServing).await;
    let _serving = AbortOnDropHandle::new(tokio::spawn(Server::builder().add_service(health).serve_with_incoming(TcpIncoming::from(listener))));
    let closed = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));

    let (id, _) = start_container("host", &["--entrypoint", "sleep", &image("traefik")?, "infinity"])?;
    let host = Container { docker: &engine, namespace: Namespace::new(env!("CARGO_PKG_NAME")), id, concurrency: NonZero::<usize>::MIN };
    let http = |protocol| Question::Http { protocol, hostname: None, path: "/".to_owned() };
    let grpc = |service: &str| Question::Grpc { service: service.to_owned() };
    let questions = [
        (backend, http(Protocol::Http2), true),
        (backend, http(Protocol::Http1), false),
        (backend, grpc(""), true),
        (backend, grpc(SERVICE), true),
        (backend, grpc("orders.v1.Archive"), false),
        (backend, grpc("orders.v2.Orders"), false),
        (backend, Question::Connection, true),
        (closed, Question::Connection, false),
        (closed, grpc(""), false),
    ];
    let requests = questions.iter().map(|(endpoint, question, _)| HealthRequest { endpoint: (*endpoint).into(), question: question.clone(), timeout: Duration::from_secs(2) }).collect::<Vec<_>>();
    let answers = host.check(&requests).await?;
    let is_up = answers.iter().map(|answer| *answer == Ok(StatusCode::OK)).collect::<Vec<_>>();
    assert_eq!(is_up, questions.map(|(.., is_up)| is_up), "{answers:?}");
    Ok(())
}
