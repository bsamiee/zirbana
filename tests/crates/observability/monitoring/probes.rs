use core::future::pending;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Redirect;
use axum::routing::get;
use futures::{StreamExt, stream};
use jiff::Timestamp;
use rcgen::{CertificateParams, KeyPair};
use reqwest::Url;
use rstest::rstest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use zirbana_monitoring::Probe;
use zirbana_monitoring::probes::{HttpRequest, Target};

use crate::Failure;
use crate::objectives::PROBE;

// --- [FIXTURES] ------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(8);

async fn served() -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let stalled = || Body::from_stream(stream::once(async { Ok::<_, io::Error>(Bytes::from_static(b"begun")) }).chain(stream::once(pending())));
    let router = Router::new()
        .route("/ready", get(async || "ready"))
        .route("/missing", get(async || StatusCode::NOT_FOUND))
        .route("/moved", get(async || Redirect::temporary("/ready")))
        .route("/named", get(async |headers: HeaderMap| if headers.contains_key("user-agent") { StatusCode::OK } else { StatusCode::FORBIDDEN }))
        .route("/endless", get(async || Body::from_stream(stream::repeat_with(|| Ok::<_, io::Error>(Bytes::from_static(&[0; 8_192]))))))
        .route("/stalled", get(async move || stalled()));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?.to_string();
    Ok((address, JoinSet::from_iter([axum::serve(listener, router).into_future()])))
}

fn certificate(expires: i32) -> Result<(CertificateDer<'static>, ServerConfig), Failure> {
    let mut stated = CertificateParams::new(["localhost".to_owned()])?;
    stated.not_after = rcgen::date_time_ymd(expires, 1, 1);
    let key = KeyPair::generate()?;
    let held = stated.self_signed(&key)?.der().clone();
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    Ok((held.clone(), config.with_single_cert(vec![held], PrivateKeyDer::try_from(key.serialize_der())?)?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::answered("http", "/ready", Some(200), None)]
#[case::missing("http", "/missing", Some(404), Some("404"))]
#[case::moved("http", "/moved", Some(307), Some("307"))]
#[case::stalled("http", "/stalled", Some(200), Some("timeout"))]
#[case::named("http", "/named", Some(200), None)]
#[case::endless("http", "/endless", Some(200), None)]
#[case::connected("tcp", "", None, None)]
#[case::plain_where_tls_is_due("tls", "", None, Some("tls"))]
#[case::plain_where_https_is_due("https", "/ready", None, Some("tls"))]
#[tokio::test]
async fn a_check_reports_the_answer_or_the_step_that_failed(#[case] scheme: &str, #[case] path: &str, #[case] status: Option<u16>, #[case] failure: Option<&str>) -> Result<(), Failure> {
    let (address, _serving) = served().await?;
    let target = Target::try_from(format!("{scheme}://{address}{path}").parse::<Url>()?)?;
    let limit = if failure == Some("timeout") { Duration::from_millis(300) } else { PATIENCE };
    let check = Probe::new(PROBE, target, &[], PATIENCE)?.timeout(limit).check().await;
    assert_eq!((check.answer.status, check.answer.failure.as_ref().map(|failure| failure.kind.as_str())), (status, failure), "{check:?}");
    Ok(())
}

#[tokio::test]
async fn a_check_accepts_the_stated_statuses_and_shows_no_credentials() -> Result<(), Failure> {
    let (address, _serving) = served().await?;
    let endpoint = format!("http://ann:secret@{address}/missing?token=secret").parse::<Url>()?;
    let request = HttpRequest { expected: StatusCode::NOT_FOUND..=StatusCode::NOT_FOUND, ..endpoint.into() };
    let check = Probe::new(PROBE, Target::Http(request), &[], PATIENCE)?.check().await;
    assert_eq!((check.answer.failure, check.endpoint), (None, format!("http://{address}/missing")));
    Ok(())
}

#[rstest]
#[case::tcp("tcp://[::1]:1")]
#[case::tls("tls://[::1]:1")]
#[case::http("http://[::1]:1/")]
#[tokio::test]
async fn a_check_of_an_ipv6_address_names_its_endpoint_as_a_url(#[case] endpoint: &str) -> Result<(), Failure> {
    let check = Probe::new(PROBE, Target::try_from(endpoint.parse::<Url>()?)?, &[], PATIENCE)?.check().await;
    assert_eq!((check.endpoint.as_str(), check.answer.failure.map(|failure| failure.kind)), (endpoint, Some("connect".to_owned())));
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
        let mut open = JoinSet::new();
        for config in configs {
            let accepting = TlsAcceptor::from(Arc::new(config)).accept(listener.accept().await?.0);
            open.spawn(async move {
                let mut secured = accepting.await?;
                while secured.read(&mut [0; 1024]).await? > 0 {
                    secured.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await?;
                }
                io::Result::Ok(())
            });
        }
        pending::<io::Result<()>>().await
    }]);
    let probe = Probe::new(PROBE, target, &trusted, PATIENCE)?;
    let mut expiries = Vec::new();
    for _ in 0..3 {
        let answer = probe.check().await.answer;
        expiries.push(answer.certificate_expires.filter(|_| answer.failure.is_none()).map(|at| at.to_string()));
    }
    assert_eq!(expiries, [Some("2040-01-01T00:00:00Z".to_owned()), Some("2050-01-01T00:00:00Z".to_owned()), None], "a new connection each time, and no trust in the third");
    Ok(())
}

#[tokio::test]
async fn a_probe_checks_once_in_every_interval() -> Result<(), Failure> {
    const EVERY: Duration = Duration::from_millis(20);
    let (address, _serving) = served().await?;
    let probe = Probe::new(PROBE, Target::try_from(format!("tcp://{address}").parse::<Url>()?)?, &[], EVERY)?;
    let checks = probe.checks().take(5).collect::<Vec<_>>().await;
    let intervals = checks.iter().map(|check| check.started.as_nanosecond() / EVERY.as_nanos().cast_signed()).collect::<BTreeSet<_>>();
    assert_eq!(intervals.len(), checks.len(), "{:?}", checks.iter().map(|check| check.started).collect::<Vec<Timestamp>>());
    Ok(())
}
