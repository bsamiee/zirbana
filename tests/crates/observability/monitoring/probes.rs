use core::future::pending;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::time::Duration;
use std::{io, sync::Arc};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::header::{CONTENT_TYPE, USER_AGENT};
use axum::http::{HeaderMap, StatusCode};
use axum::{response::Redirect, routing::get};
use futures::{StreamExt, stream};
use itertools::Itertools;
use rcgen::{CertificateParams, KeyPair};
use reqwest::Url;
use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::{task::JoinSet, time::timeout};
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, rustls::crypto::aws_lc_rs};
use tonic::service::Routes;
use tonic_health::ServingStatus;
use tonic_health::server::health_reporter;
use zirbana_faults::wire::served;
use zirbana_monitoring::Probe;
use zirbana_monitoring::probes::{FailureKind, HttpRequest, Target, Validity};

use crate::{Failure, PROBE, at};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(8);

// --- [FIXTURES] ------------------------------------------------------------------------

fn answers() -> Router {
    let stalled = || Body::from_stream(stream::once(async { Ok::<_, io::Error>(Bytes::from_static(b"begun")) }).chain(stream::once(pending())));
    Router::new()
        .route("/ready", get(async |headers: HeaderMap| if headers.contains_key(USER_AGENT) { StatusCode::OK } else { StatusCode::FORBIDDEN }))
        .route("/missing", get(async || StatusCode::NOT_FOUND))
        .route("/moved", get(async || Redirect::temporary("/ready")))
        .route("/endless", get(async || Body::from_stream(stream::repeat_with(|| Ok::<_, io::Error>(Bytes::from_static(&[0; 8_192]))))))
        .route("/stalled", get(async move || stalled()))
        .route("/events", get(async move || ([(CONTENT_TYPE, "Text/Event-Stream; charset=utf-8")], stalled())))
}

async fn health() -> Router {
    let (reporter, server) = health_reporter();
    reporter.set_service_status("shop.Mail", ServingStatus::NotServing).await;
    Routes::new(server).into_axum_router()
}

fn certificate(expires: i32) -> Result<(CertificateDer<'static>, ServerConfig), Failure> {
    let mut parameters = CertificateParams::new(["localhost".to_owned()])?;
    parameters.not_after = rcgen::date_time_ymd(expires, 1, 1);
    let key = KeyPair::generate()?;
    let certificate = parameters.self_signed(&key)?.der().clone();
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    Ok((certificate.clone(), config.with_single_cert(vec![certificate], PrivateKeyDer::try_from(key.serialize_der())?)?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::answered("http://PLAIN/ready", Some(200), None)]
#[case::missing("http://PLAIN/missing", Some(404), Some(FailureKind::Status(StatusCode::NOT_FOUND)))]
#[case::moved("http://PLAIN/moved", Some(307), Some(FailureKind::Status(StatusCode::TEMPORARY_REDIRECT)))]
#[case::stalled("http://PLAIN/stalled", Some(200), Some(FailureKind::Timeout))]
#[case::endless("http://PLAIN/endless", Some(200), None)]
#[case::events_without_an_end("http://PLAIN/events", Some(200), None)]
#[case::connected("tcp://PLAIN", None, None)]
#[case::plain_where_tls_is_due("tls://PLAIN", None, Some(FailureKind::Tls))]
#[case::plain_where_https_is_due("https://PLAIN/ready", None, Some(FailureKind::Tls))]
#[case::closed_tcp_port("tcp://CLOSED", None, Some(FailureKind::Connect))]
#[case::closed_http_port("http://CLOSED/", None, Some(FailureKind::Connect))]
#[case::healthy_server("grpc://HEALTH", Some(200), None)]
#[case::service_that_is_down("grpc://HEALTH/shop.Mail", Some(200), Some(FailureKind::NotServing))]
#[case::service_the_server_does_not_know("grpc://HEALTH/shop.Cart", Some(200), Some(FailureKind::UnknownService))]
#[case::server_without_health_checks("grpc://GRPC", Some(200), None)]
#[case::service_that_nobody_can_ask_about("grpc://GRPC/shop.Cart", Some(200), Some(FailureKind::Refused))]
#[case::server_without_grpc("grpc://PLAIN", Some(404), Some(FailureKind::Status(StatusCode::NOT_FOUND)))]
#[tokio::test]
async fn a_check_reports_the_answer_or_the_step_that_failed(#[case] endpoint: &str, #[case] status: Option<u16>, #[case] failure: Option<FailureKind>) -> Result<(), Failure> {
    let ((plain, _answering), (grpc, _unchecked), (health, _checked)) = (served(answers()).await?, served(Routes::default().into_axum_router()).await?, served(health().await).await?);
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?.local_addr()?.to_string();
    let hosts = [("PLAIN", plain), ("GRPC", grpc), ("HEALTH", health), ("CLOSED", closed)];
    let endpoint = hosts.iter().fold(endpoint.to_owned(), |endpoint, (name, address)| endpoint.replace(name, address.trim_start_matches("http://")));
    let limit = if failure == Some(FailureKind::Timeout) { Duration::from_millis(300) } else { PATIENCE };
    let check = Probe::new(PROBE, Target::try_from(endpoint.parse::<Url>()?)?, &[], PATIENCE)?.timeout(limit).check().await;
    assert_eq!((check.status, check.failure.as_ref().map(|refusal| refusal.kind)), (status, failure), "{check:?}");
    Ok(())
}

#[tokio::test]
async fn a_check_accepts_the_stated_statuses_and_shows_no_credentials() -> Result<(), Failure> {
    let (served, _serving) = served(answers()).await?;
    let endpoint = format!("{}/missing?token=secret", served.replace("//", "//ann:secret@")).parse::<Url>()?;
    let request = HttpRequest { expected: StatusCode::NOT_FOUND..=StatusCode::NOT_FOUND, ..endpoint.into() };
    let check = Probe::new(PROBE, Target::Http(request), &[], PATIENCE)?.check().await;
    assert_eq!((check.failure, check.endpoint), (None, format!("{served}/missing")));
    Ok(())
}

#[tokio::test]
async fn a_check_passes_over_the_address_that_answers_while_the_other_is_dead() -> Result<(), Failure> {
    let answering = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = answering.local_addr()?.port();
    let dead = TcpSocket::new_v6()?;
    dead.bind((Ipv6Addr::LOCALHOST, port).into())?;
    let _dead = dead.listen(1)?;
    let queued = async |()| Some((timeout(Duration::from_millis(300), TcpStream::connect((Ipv6Addr::LOCALHOST, port))).await.ok()?.ok()?, ()));
    let _filling = stream::unfold((), queued).collect::<Vec<_>>().await;
    let check = Probe::new(PROBE, Target::try_from(format!("tcp://localhost:{port}").parse::<Url>()?)?, &[], PATIENCE)?.check().await;
    assert_eq!((check.peer, check.failure), (Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), None));
    Ok(())
}

#[rstest]
#[case::https("https")]
#[case::tls("tls")]
#[tokio::test]
async fn a_renewed_certificate_shows_on_the_next_check(#[case] scheme: &str) -> Result<(), Failure> {
    let (first, second) = (certificate(2040)?, certificate(2050)?);
    let trusted = [first.0, second.0];
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let target = Target::try_from(format!("{scheme}://localhost:{}", listener.local_addr()?.port()).parse::<Url>()?)?;
    let configs = [first.1, second.1, certificate(2060)?.1];
    let _serving = JoinSet::from_iter([async move {
        for config in configs {
            let Ok(mut secured) = TlsAcceptor::from(Arc::new(config)).accept(listener.accept().await?.0).await else { continue };
            while secured.read(&mut [0; 1024]).await.is_ok_and(|read| read > 0) {
                secured.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await?;
            }
        }
        io::Result::Ok(())
    }]);
    let probe = Probe::new(PROBE, target, &trusted, PATIENCE)?;
    let mut expiries = Vec::new();
    for _ in 0..3 {
        let check = probe.check().await;
        expiries.push(check.certificate.filter(|_| check.failure.is_none()).map(|validity| validity.until.to_string()));
    }
    assert_eq!(expiries, [Some("2040-01-01T00:00:00Z".to_owned()), Some("2050-01-01T00:00:00Z".to_owned()), None], "a new connection each time, and no trust in the third");
    Ok(())
}

#[test]
fn a_certificate_loses_its_lifetime_evenly() {
    let left = [100, 125, 300].map(|second| Validity { from: at(100), until: at(200) }.left(at(second)).to_bits());
    assert_eq!(left, [1.0, 0.75, 0.0].map(f64::to_bits));
}

#[tokio::test]
async fn a_probe_checks_once_in_every_interval() -> Result<(), Failure> {
    const EVERY: Duration = Duration::from_millis(20);
    let (served, _serving) = served(answers()).await?;
    let probe = Probe::new(PROBE, Target::try_from(served.replace("http", "tcp").parse::<Url>()?)?, &[], EVERY)?;
    let checks = probe.checks().take(5).collect::<Vec<_>>().await;
    assert!(checks.iter().map(|check| check.started.as_nanosecond() / EVERY.as_nanos().cast_signed()).all_unique(), "{checks:?}");
    Ok(())
}
