use core::error::Error;
use core::fmt;
use core::net::IpAddr;
use core::ops::RangeInclusive;
use core::time::Duration;
use std::error::Report;
use std::sync::Arc;

use futures::stream::{self, Stream};
use jiff::Timestamp;
use reqwest::header::HeaderMap;
use reqwest::redirect::Policy;
use reqwest::tls::TlsInfo;
use reqwest::{Client, Method, StatusCode, Url};
use rustls_platform_verifier::Verifier;
use serde::Serialize;
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::Resumption;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig};
use url::{Host, Position};
use x509_parser::certificate::X509Certificate;
use x509_parser::prelude::FromDer;

use crate::errors::InvalidSetting;
use crate::objectives::{Interval, shown};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Probe<'name> {
    identity: ProbeIdentity<'name>,
    endpoint: String,
    connection: Connection,
    interval: Interval,
    timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProbeIdentity<'name> {
    pub namespace: &'name str,
    pub environment: &'name str,
    pub name: &'name str,
    pub location: &'name str,
}

#[derive(Debug, Clone)]
pub enum Target {
    Http(HttpRequest),
    Tcp(Address),
    Tls(Address),
}

#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub endpoint: Url,
    pub method: Method,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub expected: RangeInclusive<StatusCode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone)]
enum Connection {
    Http(Client, HttpRequest),
    Tcp(Address),
    Tls(Arc<ClientConfig>, ServerName<'static>, Address),
}

#[derive(Debug, Clone, Serialize)]
pub struct Check<'name> {
    pub probe: ProbeIdentity<'name>,
    pub endpoint: String,
    pub started: Timestamp,
    pub elapsed: Duration,
    #[serde(flatten)]
    pub answer: Answer,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Answer {
    pub method: Option<String>,
    pub status: Option<u16>,
    pub peer: Option<IpAddr>,
    pub certificate_expires: Option<Timestamp>,
    pub failure: Option<Failure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub started: Timestamp,
    pub elapsed: Duration,
    pub failure: Option<String>,
    pub certificate_expires: Option<Timestamp>,
}

impl From<&Check<'_>> for CheckResult {
    fn from(Check { started, elapsed, answer, .. }: &Check<'_>) -> Self {
        Self { started: *started, elapsed: *elapsed, failure: answer.failure.as_ref().map(|failure| failure.kind.clone()), certificate_expires: answer.certificate_expires }
    }
}

impl From<Url> for HttpRequest {
    fn from(endpoint: Url) -> Self { Self { endpoint, method: Method::GET, headers: HeaderMap::new(), body: Vec::new(), expected: StatusCode::OK..=StatusCode::IM_USED } }
}

impl TryFrom<Url> for Target {
    type Error = InvalidSetting;

    fn try_from(url: Url) -> Result<Self, Self::Error> {
        let address = |standard| {
            let host = match url.host() {
                Some(Host::Domain(name)) if !name.is_empty() => name.to_owned(),
                Some(Host::Ipv4(address)) => address.to_string(),
                Some(Host::Ipv6(address)) => address.to_string(),
                Some(Host::Domain(_)) | None => return Err(InvalidSetting::new("endpoint", "names no host")),
            };
            Ok(Address { host, port: url.port().or(standard).ok_or_else(|| InvalidSetting::new("endpoint", "names no port"))? })
        };
        match url.scheme() {
            "http" | "https" => Ok(Self::Http(url.into())),
            "tcp" => address(None).map(Self::Tcp),
            "tls" => address(Some(443)).map(Self::Tls),
            scheme => Err(InvalidSetting::new("endpoint", format!("uses {scheme}, where a probe reads http, https, tcp or tls"))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHECKS]

impl<'name> Probe<'name> {
    pub fn new(identity: ProbeIdentity<'name>, target: Target, certificates: &[CertificateDer<'static>], interval: Duration) -> Result<Self, InvalidSetting> {
        let endpoint = match &target {
            Target::Http(request) => {
                let mut shown = request.endpoint.clone();
                (shown.set_username("").is_ok() && shown.set_password(None).is_ok()).ok_or_else(|| InvalidSetting::new("endpoint", "names no host"))?;
                shown[..Position::AfterPath].to_owned()
            }
            Target::Tcp(Address { host, port }) => format!("tcp://{host}:{port}"),
            Target::Tls(Address { host, port }) => format!("tls://{host}:{port}"),
        };
        let connection = match target {
            Target::Http(request) => {
                matches!(request.endpoint.scheme(), "http" | "https").ok_or_else(|| InvalidSetting::new("endpoint", "is no HTTP or HTTPS address"))?;
                (!request.expected.is_empty()).ok_or_else(|| InvalidSetting::new("status", "names no HTTP status"))?;
                let client = Client::builder().redirect(Policy::none()).pool_max_idle_per_host(0).tls_info(true).tls_backend_preconfigured(tls(certificates)?);
                Connection::Http(client.build().map_err(|source| InvalidSetting::new("endpoint", Report::new(source).to_string()))?, request)
            }
            Target::Tcp(address) => Connection::Tcp(address),
            Target::Tls(address) => {
                let name = ServerName::try_from(address.host.clone()).map_err(|source| InvalidSetting::new("endpoint", source.to_string()))?;
                Connection::Tls(Arc::new(tls(certificates)?), name, address)
            }
        };
        Ok(Self { identity, endpoint, connection, interval: Interval::new(interval)?, timeout: interval })
    }

    #[must_use]
    pub fn timeout(self, limit: Duration) -> Self { Self { timeout: limit.min(self.timeout), ..self } }

    pub async fn check(&self) -> Check<'name> { self.perform(Timestamp::now()).await }

    pub fn checks(self) -> impl Stream<Item = Check<'name>> {
        stream::unfold((None, self), async |(last, probe)| {
            let (index, started) = next_interval(probe.interval, last).await;
            Some((probe.perform(started).await, (Some(index), probe)))
        })
    }

    async fn perform(&self, started: Timestamp) -> Check<'name> {
        let clock = Instant::now();
        let answered = timeout(self.timeout, self.connection.attempt()).await;
        let elapsed = clock.elapsed();
        let answer = answered.unwrap_or_else(|_| Failure { kind: "timeout".to_owned(), message: format!("no complete answer within {}", shown(self.timeout)) }.into());
        Check { probe: self.identity, endpoint: self.endpoint.clone(), started, elapsed, answer }
    }
}

fn tls(certificates: &[CertificateDer<'static>]) -> Result<ClientConfig, InvalidSetting> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let config = Verifier::new_with_extra_roots(certificates.iter().cloned(), Arc::clone(&provider)).and_then(|verifier| {
        let versions = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions()?;
        let mut config = versions.dangerous().with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth();
        config.resumption = Resumption::disabled();
        Ok::<_, rustls::Error>(config)
    });
    config.map_err(|source| InvalidSetting::new("certificates", source.to_string()))
}

async fn next_interval(interval: Interval, last: Option<i128>) -> (i128, Timestamp) {
    loop {
        let now = Timestamp::now();
        match interval.index(now) {
            index if last == Some(index) => sleep(interval.remaining(now)).await,
            index => break (index, now),
        }
    }
}

// --- [CONNECTIONS]

impl Connection {
    async fn attempt(&self) -> Answer {
        match self {
            Self::Http(client, request) => request.exchange(client).await,
            Self::Tcp(address) => address.connect().await.map_or_else(Answer::from, |(_, peer)| Answer { peer: Some(peer), ..Answer::default() }),
            Self::Tls(config, name, address) => match address.connect().await {
                Err(failure) => failure.into(),
                Ok((stream, peer)) => match TlsConnector::from(Arc::clone(config)).connect(name.clone(), stream).await {
                    Err(source) => Answer { peer: Some(peer), ..Failure::new("tls", source).into() },
                    Ok(secured) => {
                        let certificate = secured.get_ref().1.peer_certificates().and_then(<[_]>::first);
                        Answer { peer: Some(peer), certificate_expires: certificate.and_then(|held| expiry(held)), ..Answer::default() }
                    }
                },
            },
        }
    }
}

impl Address {
    async fn connect(&self) -> Result<(TcpStream, IpAddr), Failure> {
        let addresses = lookup_host((self.host.as_str(), self.port)).await.map_err(|source| Failure::new("dns", source))?.collect::<Vec<_>>();
        let connected = TcpStream::connect(addresses.as_slice()).await.and_then(|stream| stream.peer_addr().map(|peer| (stream, peer.ip())));
        connected.map_err(|source| Failure::new("connect", source))
    }
}

impl HttpRequest {
    async fn exchange(&self, client: &Client) -> Answer {
        let Self { endpoint, method, headers, body, expected } = self;
        let sent = Answer { method: Some(method.to_string()), ..Answer::default() };
        match client.request(method.clone(), endpoint.clone()).headers(headers.clone()).body(body.clone()).send().await {
            Err(source) => Answer { failure: Some(source.into()), ..sent },
            Ok(mut response) => {
                let status = response.status();
                let certificate_expires = response.extensions().get::<TlsInfo>().and_then(TlsInfo::peer_certificate).and_then(expiry);
                let answer = Answer { status: Some(status.as_u16()), peer: response.remote_addr().map(|peer| peer.ip()), certificate_expires, ..sent };
                let failure = if expected.contains(&status) {
                    loop {
                        match response.chunk().await {
                            Ok(Some(_)) => (),
                            Ok(None) => break None,
                            Err(source) => break Some(source.into()),
                        }
                    }
                } else {
                    Some(Failure { kind: status.as_str().to_owned(), message: status.to_string() })
                };
                Answer { failure, ..answer }
            }
        }
    }
}

fn expiry(certificate: &[u8]) -> Option<Timestamp> { Timestamp::from_second(X509Certificate::from_der(certificate).ok()?.1.validity().not_after.timestamp()).ok() }

// --- [PRESENTATION]

impl fmt::Display for ProbeIdentity<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}/{} · {} at {}", self.namespace, self.environment, self.name, self.location) }
}

impl Failure {
    fn new(kind: &str, source: impl Error) -> Self { Self { kind: kind.to_owned(), message: Report::new(source).to_string() } }
}

impl From<Failure> for Answer {
    fn from(failure: Failure) -> Self { Self { failure: Some(failure), ..Self::default() } }
}

impl From<reqwest::Error> for Failure {
    fn from(source: reqwest::Error) -> Self {
        let kind = match &source {
            _ if source.is_dns() => "dns",
            _ if source.is_connect() => "connect",
            _ if source.is_decode() || source.is_body() => "body",
            _ => "request",
        };
        Self::new(kind, source.without_url())
    }
}

impl fmt::Display for Check<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { probe, endpoint, started, elapsed, answer: Answer { method, status, certificate_expires, failure, .. } } = self;
        write!(out, "{started} · {}{endpoint} · {} · {:.3}s", method.as_ref().map_or_default(|method| format!("{method} ")), probe.location, elapsed.as_secs_f64())?;
        status.iter().try_for_each(|status| write!(out, " · {status}"))?;
        certificate_expires.iter().try_for_each(|expires| write!(out, " · certificate expires {expires}"))?;
        failure.iter().try_for_each(|Failure { kind, message }| write!(out, " · failed {kind} · {message}"))
    }
}
