use core::future::ready;
use core::{error::Error, net::SocketAddr};
use std::collections::{BTreeMap, HashMap};
use std::io;

use axum::body::{Body, Bytes};
use axum::extract::Path;
use axum::http::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use axum::{Router, routing::post};
use futures::{StreamExt, stream};
use http_body_util::{BodyExt, Full};
use tokio::net::TcpStream;
use tokio_util::task::AbortOnDropHandle;
use tonic::transport::Server;
use zirbana_docker_tests::{docker, image};
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Metrics, Startup, Tls};
use zirbana_reverse_proxy::traefik::{Backend, Http, Protocol, Revision, Route, Routes};
use zirbana_telemetry::metrics::{Point, points};
use zirbana_telemetry::signals::text;

use super::fixtures::{DIRECTORY, HTTP, WITHIN, connect, create_network, start_container, start_proxy};

// --- [FIXTURES] ------------------------------------------------------------------------

fn status(code: u16) -> HeaderMap { HeaderMap::from_iter([(HeaderName::from_static("grpc-status"), HeaderValue::from(code))]) }

fn calls() -> Router {
    const GRPC: [(HeaderName, &str); 1] = [(CONTENT_TYPE, "application/grpc")];
    let ended = async |Path(code): Path<u16>| (GRPC, Body::new(Full::new(Bytes::from_static(&[0; 5])).with_trailers(ready(Some(Ok(status(code)))))));
    let refused = async |Path(code): Path<u16>| (GRPC, status(code));
    Router::new().route("/ended/{code}", post(ended)).route("/refused/{code}", post(refused))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn calls_count_for_their_route_with_and_without_tls_and_have_an_outcome_only_when_the_server_refuses_them_before_it_answers() -> Result<(), Box<dyn Error>> {
    const BACKEND: u16 = 8080;
    const DIALED: &str = "8081";
    const FRONT: EntryPoint<'static> = EntryPoint { tls: Tls::Optional, ..HTTP };
    let (engine, network) = (connect()?, create_network()?);
    let command = ["--publish", &format!("127.0.0.1::{DIALED}"), "--entrypoint", "nc", &image("traefik")?, "-l", "-p", DIALED, "-e", "nc", "-l", "-p", &BACKEND.to_string()];
    let (relay, address) = start_container(&network, &command)?;
    let startup = Startup { directory: DIRECTORY, entry_points: &[FRONT], metrics: Some(Metrics { .. }), .. };
    let proxy = start_proxy(&engine, &network, &[], startup.arguments()).await?;
    let dialed = TcpStream::connect(docker(&["port", &relay, &format!("{DIALED}/tcp")], "")?).await?;
    let incoming = stream::iter([Ok::<_, io::Error>(dialed)]).chain(stream::pending());
    let _serving = AbortOnDropHandle::new(tokio::spawn(Server::builder().add_routes(calls().into()).serve_with_incoming(incoming)));
    let backends = [Backend { endpoint: SocketAddr::new(address.parse()?, BACKEND).into(), protocol: Protocol::Http2, .. }].into();
    let route = Route { entry_point: FRONT.into(), http: Some(Http { .. }), revisions: BTreeMap::from([("v1".to_owned(), Revision { backends, .. })]) };
    proxy.install(&proxy.loaded().await?, [("shop", &Routes::new([route.clone()])?)], WITHIN).await?;

    let calls = ["http://127.0.0.1/ended/0", "http://127.0.0.1/ended/13", "https://127.0.0.1:80/refused/12"];
    let calls = calls.map(|call| format!("wget -qO /dev/null --no-check-certificate --header 'content-type: application/grpc' --post-data call {call}"));
    proxy.host.exec(&calls.join(" && "))?;
    let traffic = proxy.traffic().await?;
    let received = traffic.route(&route.name());
    let received = received.iter().flat_map(points).flat_map(Point::readings).filter(|reading| reading.name.starts_with("route."));
    assert_eq!(
        received.map(|reading| (reading.name.into_owned(), reading.value)).collect::<HashMap<_, _>>(),
        HashMap::from([("route.requests", Some(3.0)), ("route.errors", Some(1.0))].map(|(name, count)| (name.to_owned(), count)))
    );
    assert_eq!(traffic.connections.keys().map(String::as_str).collect::<Vec<_>>(), ["traefik", FRONT.name]);
    let mut revisions = traffic.revisions(&route.name(), |_| None);
    let requests = revisions.remove("v1").ok_or("Traefik counted no request")?;
    assert!(revisions.is_empty(), "{revisions:?}");
    let counts = points(&requests).flat_map(Point::readings).filter(|reading| reading.name.ends_with("_count"));
    let outcomes = counts.map(|reading| (["rpc.system.name", "rpc.response.status_code", "error.type"].map(|key| text(reading.point.attributes, key)), reading.value)).collect::<HashMap<_, _>>();
    let refused = [Some("grpc"), Some("UNIMPLEMENTED"), Some("UNIMPLEMENTED")];
    assert_eq!(outcomes, HashMap::from([([Some("grpc"), None, None], Some(2.0)), (refused, Some(1.0))]), "Traefik sees no trailer, so a success and a failure look the same");
    Ok(())
}
