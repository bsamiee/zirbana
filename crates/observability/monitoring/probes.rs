use core::error::Error;
use core::net::IpAddr;
use core::ops::RangeInclusive;
use core::time::Duration;
use core::{fmt, iter};
use std::error::Report;
use std::io;
use std::sync::Arc;

use futures::stream::{self, Stream};
use jiff::Timestamp;
use reqwest::header::HeaderMap;
use reqwest::redirect::Policy;
use reqwest::tls::TlsInfo;
use reqwest::{Client, ClientBuilder, Method, StatusCode, Url};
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
use x509_cert::Certificate;
use x509_cert::der::Decode;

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
    pub answer_limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub host: Host<String>,
    pub port: u16,
}

#[derive(Debug, Clone)]
enum Connection {
    Http(Client, HttpRequest),
    Socket(Address, Option<(Arc<ClientConfig>, ServerName<'static>)>),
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
    fn from(endpoint: Url) -> Self { Self { endpoint, method: Method::GET, headers: HeaderMap::new(), body: Vec::new(), expected: StatusCode::OK..=StatusCode::IM_USED, answer_limit: 1024 * 1024 } }
}

impl TryFrom<Url> for Target {
    type Error = InvalidSetting;

    fn try_from(url: Url) -> Result<Self, Self::Error> {
        let address = |standard| {
            let host = Host::parse(url.host_str().unwrap_or_default()).map_err(|source| InvalidSetting::new("endpoint", format!("names no host: {source}")))?;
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
        let (endpoint, connection) = match target {
            Target::Http(request) => {
                (!request.expected.is_empty()).ok_or_else(|| InvalidSetting::new("status", "names no HTTP status"))?;
                let (endpoint, tls) = (&request.endpoint, tls(certificates)?);
                let client = client("endpoint", endpoint, |client| client.pool_max_idle_per_host(0).tls_info(true).tls_backend_preconfigured(tls))?;
                (format!("{}{}", &endpoint[..Position::BeforeUsername], &endpoint[Position::BeforeHost..Position::AfterPath]), Connection::Http(client, request))
            }
            Target::Tcp(address) => (format!("tcp://{address}"), Connection::Socket(address, None)),
            Target::Tls(address) => {
                let name = ServerName::try_from(address.name()).map_err(|source| InvalidSetting::new("endpoint", source.to_string()))?;
                (format!("tls://{address}"), Connection::Socket(address, Some((Arc::new(tls(certificates)?), name))))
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
        let mut answer = Answer::default();
        let expired = |_| Err(Failure { kind: "timeout".to_owned(), message: format!("no complete answer within {}", shown(self.timeout)) });
        let failure = timeout(self.timeout, self.connection.attempt(&mut answer)).await.unwrap_or_else(expired).err();
        Check { probe: self.identity, endpoint: self.endpoint.clone(), started, elapsed: clock.elapsed(), answer: Answer { failure, ..answer } }
    }
}

pub(crate) fn client(setting: &'static str, endpoint: &Url, configure: impl FnOnce(ClientBuilder) -> ClientBuilder) -> Result<Client, InvalidSetting> {
    matches!(endpoint.scheme(), "http" | "https").ok_or_else(|| InvalidSetting::new(setting, "is no HTTP or HTTPS address"))?;
    let client = Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"))).redirect(Policy::none());
    let client = match endpoint.host() {
        Some(Host::Domain("localhost")) => client.no_proxy(),
        Some(Host::Ipv4(address)) if address.is_loopback() => client.no_proxy(),
        Some(Host::Ipv6(address)) if address.is_loopback() => client.no_proxy(),
        _ => client,
    };
    configure(client).build().map_err(|source| InvalidSetting::new(setting, Report::new(source).to_string()))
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
            index if last == Some(index) => sleep(interval.start(index + 1).duration_since(now).unsigned_abs()).await,
            index => break (index, now),
        }
    }
}

// --- [CONNECTIONS]

impl Connection {
    async fn attempt(&self, answer: &mut Answer) -> Result<(), Failure> {
        match self {
            Self::Http(client, HttpRequest { endpoint, method, headers, body, expected, answer_limit }) => {
                answer.method = Some(method.to_string());
                let mut response = client.request(method.clone(), endpoint.clone()).headers(headers.clone()).body(body.clone()).send().await?;
                let status = response.status();
                answer.status = Some(status.as_u16());
                answer.peer = response.remote_addr().map(|peer| peer.ip());
                answer.certificate_expires = response.extensions().get::<TlsInfo>().and_then(TlsInfo::peer_certificate).and_then(expiry);
                expected.contains(&status).ok_or_else(|| Failure { kind: status.as_str().to_owned(), message: status.to_string() })?;
                let mut read = 0;
                while read < *answer_limit
                    && let Some(part) = response.chunk().await?
                {
                    read += part.len();
                }
            }
            Self::Socket(address, tls) => {
                let addresses = lookup_host((address.name(), address.port)).await.map_err(|source| Failure::new("dns", source))?.collect::<Vec<_>>();
                let stream = TcpStream::connect(addresses.as_slice()).await.map_err(|source| Failure::new("connect", source))?;
                answer.peer = stream.peer_addr().ok().map(|peer| peer.ip());
                if let Some((config, name)) = tls {
                    let secured = TlsConnector::from(Arc::clone(config)).connect(name.clone(), stream).await.map_err(|source| Failure::new("tls", source))?;
                    answer.certificate_expires = secured.get_ref().1.peer_certificates().and_then(<[_]>::first).and_then(|held| expiry(held));
                }
            }
        }
        Ok(())
    }
}

impl Address {
    fn name(&self) -> String {
        match &self.host {
            Host::Ipv6(address) => address.to_string(),
            host => host.to_string(),
        }
    }
}

fn expiry(certificate: &[u8]) -> Option<Timestamp> {
    Timestamp::from_duration(Certificate::from_der(certificate).ok()?.tbs_certificate().validity().not_after.to_unix_duration().try_into().ok()?).ok()
}

// --- [PRESENTATION]

impl fmt::Display for ProbeIdentity<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}/{} · {} at {}", self.namespace, self.environment, self.name, self.location) }
}

impl fmt::Display for Address {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}:{}", self.host, self.port) }
}

impl Failure {
    fn new(kind: &str, source: impl Error) -> Self { Self { kind: kind.to_owned(), message: Report::new(source).to_string() } }
}

impl From<reqwest::Error> for Failure {
    fn from(source: reqwest::Error) -> Self {
        let mut causes = iter::successors(source.source(), |&cause| cause.source());
        let is_handshake = causes.any(|cause| cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref).is_some_and(|held| held.is::<io::Error>() || held.is::<rustls::Error>()));
        let kind = match &source {
            _ if source.is_dns() => "dns",
            _ if source.is_connect() && is_handshake => "tls",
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
