use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::{fmt, iter, ops::RangeInclusive, str::FromStr, time::Duration};
use std::{collections::BTreeMap, error::Report, io, sync::Arc};

use futures::future::OptionFuture;
use futures::stream::{self, FuturesUnordered, Stream, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::header::{CONTENT_TYPE, HeaderMap};
use reqwest::{Client, ClientBuilder, Method, StatusCode, Url, redirect::Policy, tls::TlsInfo};
use rustls_platform_verifier::Verifier;
use serde::{Serialize, Serializer};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig};
use tokio_rustls::{TlsConnector, rustls::client::Resumption, rustls::crypto::aws_lc_rs};
use url::{Host, Position};
use x509_cert::{Certificate, der::Decode};

use crate::InvalidSetting;
use crate::timing::{Interval, format_duration};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Probe<'name> {
    identity: ProbeIdentity<'name>,
    endpoint: String,
    connection: Connection,
    interval: Interval,
    timeout: Duration,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[display("{namespace}/{environment} · {name} at {location}")]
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{host}:{port}")]
pub struct Address {
    pub host: Host<String>,
    pub port: u16,
}

#[derive(Debug, Clone)]
enum Connection {
    Http(Client, HttpRequest),
    Socket(Address, Option<(Arc<ClientConfig>, ServerName<'static>)>),
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
pub struct Check<'name> {
    pub probe: ProbeIdentity<'name>,
    pub endpoint: String,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub started: Timestamp,
    pub elapsed: Duration = Duration::ZERO,
    pub method: Option<String> = None,
    pub status: Option<u16> = None,
    pub peer: Option<IpAddr> = None,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub certificate_expires: Option<Timestamp> = None,
    pub failure: Option<Failure> = None,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub kind: FailureKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum FailureKind {
    #[display("{}", _0.as_str())]
    Status(StatusCode),
    Transport(TransportFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum TransportFailure {
    Timeout,
    Dns,
    Connect,
    Tls,
    Request,
    Body,
}

impl FromStr for FailureKind {
    type Err = strum::ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> { text.parse().map(Self::Status).or_else(|_| text.parse().map(Self::Transport)) }
}

impl Serialize for FailureKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(self) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub started: Timestamp,
    pub elapsed: Duration,
    pub failure: Option<FailureKind>,
    pub certificate_expires: Option<Timestamp>,
}

impl From<ProbeIdentity<'_>> for BTreeMap<String, String> {
    fn from(ProbeIdentity { namespace, environment, name, location }: ProbeIdentity<'_>) -> Self {
        [("namespace", namespace), ("environment", environment), ("name", name), ("location", location)].map(|(key, value)| (key.to_owned(), value.to_owned())).into()
    }
}

impl From<&Check<'_>> for CheckResult {
    fn from(check: &Check<'_>) -> Self {
        Self { started: check.started, elapsed: check.elapsed, failure: check.failure.as_ref().map(|failure| failure.kind), certificate_expires: check.certificate_expires }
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

// --- [CHECKS]

impl<'name> Probe<'name> {
    pub fn new(identity: ProbeIdentity<'name>, target: Target, certificates: &[CertificateDer<'static>], interval: Duration) -> Result<Self, InvalidSetting> {
        let (endpoint, connection) = match target {
            Target::Http(request) => {
                (!request.expected.is_empty()).ok_or_else(|| InvalidSetting::new("status", "names no HTTP status"))?;
                let endpoint = &request.endpoint;
                let client = http_client("endpoint", endpoint, certificates, |client| client.pool_max_idle_per_host(0).tls_info(true))?;
                (format!("{}{}", &endpoint[..Position::BeforeUsername], &endpoint[Position::BeforeHost..Position::AfterPath]), Connection::Http(client, request))
            }
            Target::Tcp(address) => (format!("tcp://{address}"), Connection::Socket(address, None)),
            Target::Tls(address) => {
                let name = ServerName::try_from(address.host.to_string().trim_matches(['[', ']']).to_owned()).map_err(|source| InvalidSetting::new("endpoint", source.to_string()))?;
                (format!("tls://{address}"), Connection::Socket(address, Some((Arc::new(tls_config(certificates)?), name))))
            }
        };
        Ok(Self { identity, endpoint, connection, interval: interval.try_into()?, timeout: interval })
    }

    #[must_use]
    pub fn timeout(self, limit: Duration) -> Self { Self { timeout: limit.min(self.timeout), ..self } }

    pub async fn check(&self) -> Check<'name> {
        let clock = Instant::now();
        let mut check = Check { probe: self.identity, endpoint: self.endpoint.clone(), started: Timestamp::now(), .. };
        let expired = |_| Err(Failure { kind: FailureKind::Transport(TransportFailure::Timeout), message: format!("no complete answer within {}", format_duration(self.timeout)) });
        let failure = timeout(self.timeout, self.connection.attempt(&mut check)).await.unwrap_or_else(expired).err();
        Check { elapsed: clock.elapsed(), failure, ..check }
    }

    pub fn checks(self) -> impl Stream<Item = Check<'name>> {
        stream::unfold((None, self), async |(previous, probe)| {
            while let Some(remaining) = previous.and_then(|start| probe.interval.remaining(start, Timestamp::now())) {
                sleep(remaining).await;
            }
            let check = probe.check().await;
            let interval = probe.interval.start(check.started);
            Some((check, (Some(interval), probe)))
        })
    }
}

// --- [CONNECTIONS]

impl Connection {
    async fn attempt(&self, check: &mut Check<'_>) -> Result<(), Failure> {
        match self {
            Self::Http(client, HttpRequest { endpoint, method, headers, body, expected, answer_limit }) => {
                check.method = Some(method.to_string());
                let mut response = client.request(method.clone(), endpoint.clone()).headers(headers.clone()).body(body.clone()).send().await?;
                let status = response.status();
                check.status = Some(status.as_u16());
                check.peer = response.remote_addr().map(|peer| peer.ip());
                check.certificate_expires = response.extensions().get::<TlsInfo>().and_then(TlsInfo::peer_certificate).and_then(certificate_expiry);
                expected.contains(&status).ok_or_else(|| Failure { kind: FailureKind::Status(status), message: status.to_string() })?;
                let media = response.headers().get(CONTENT_TYPE).and_then(|header| header.to_str().ok()).and_then(|text| text.split(';').next());
                let is_event_stream = media.is_some_and(|name| name.trim().eq_ignore_ascii_case("text/event-stream"));
                let mut read = 0;
                while !is_event_stream
                    && read < *answer_limit
                    && let Some(part) = response.chunk().await?
                {
                    read += part.len();
                }
            }
            Self::Socket(address, tls) => {
                let addresses = lookup_host(address.to_string()).await.map_err(|source| Failure::new(TransportFailure::Dns, source))?.collect::<Vec<_>>();
                let stream = connect(&addresses).await.map_err(|source| Failure::new(TransportFailure::Connect, source))?;
                check.peer = stream.peer_addr().ok().map(|peer| peer.ip());
                let handshake = tls.as_ref().map(|(config, name)| TlsConnector::from(Arc::clone(config)).connect(name.clone(), stream));
                let secured = OptionFuture::from(handshake).await.transpose().map_err(|source| Failure::new(TransportFailure::Tls, source))?;
                check.certificate_expires = secured.as_ref().and_then(|tls_stream| tls_stream.get_ref().1.peer_certificates()).and_then(<[_]>::first).and_then(certificate_expiry);
            }
        }
        Ok(())
    }
}

// --- [RESULTS]

impl Failure {
    fn new(kind: TransportFailure, source: impl Error) -> Self { Self { kind: FailureKind::Transport(kind), message: Report::new(source).to_string() } }
}

impl From<reqwest::Error> for Failure {
    fn from(source: reqwest::Error) -> Self {
        let mut causes = iter::successors(source.source(), |&cause| cause.source());
        let is_handshake = causes.any(|cause| cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref).is_some_and(|inner| inner.is::<io::Error>() || inner.is::<rustls::Error>()));
        let kind = match &source {
            _ if source.is_dns() => TransportFailure::Dns,
            _ if source.is_connect() && is_handshake => TransportFailure::Tls,
            _ if source.is_connect() => TransportFailure::Connect,
            _ if source.is_decode() || source.is_body() => TransportFailure::Body,
            _ => TransportFailure::Request,
        };
        Self::new(kind, source.without_url())
    }
}

impl fmt::Display for Check<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { probe, endpoint, started, elapsed, method, status, certificate_expires, failure, .. } = self;
        write!(out, "{started} · {}{endpoint} · {} · {:.3}s", method.as_ref().map_or_default(|method| format!("{method} ")), probe.location, elapsed.as_secs_f64())?;
        status.iter().try_for_each(|status| write!(out, " · {status}"))?;
        certificate_expires.iter().try_for_each(|expires| write!(out, " · certificate expires {expires}"))?;
        failure.iter().try_for_each(|Failure { kind, message }| write!(out, " · failed {kind} · {message}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn http_client(setting: &'static str, endpoint: &Url, certificates: &[CertificateDer<'static>], configure: impl FnOnce(ClientBuilder) -> ClientBuilder) -> Result<Client, InvalidSetting> {
    let client = Client::builder().user_agent(concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"))).redirect(Policy::none());
    let is_loopback = match endpoint.host() {
        Some(Host::Domain(domain)) => domain == "localhost",
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    let client = if is_loopback { client.no_proxy() } else { client };
    let client = match endpoint.scheme() {
        "http" => Ok(match tls_config(certificates) {
            Ok(config) => client.tls_backend_preconfigured(config),
            Err(_) => client.tls_certs_only([]),
        }),
        "https" => Ok(client.tls_backend_preconfigured(tls_config(certificates)?)),
        _ => Err(InvalidSetting::new(setting, "is no HTTP or HTTPS address")),
    }?;
    configure(client).build().map_err(|source| InvalidSetting::new(setting, Report::new(source).to_string()))
}

fn tls_config(certificates: &[CertificateDer<'static>]) -> Result<ClientConfig, InvalidSetting> {
    let invalid_certificate = |source: rustls::Error| InvalidSetting::new("certificates", source.to_string());
    let provider = Arc::new(aws_lc_rs::default_provider());
    let verifier = Verifier::new_with_extra_roots(certificates.iter().cloned(), Arc::clone(&provider)).map_err(invalid_certificate)?;
    let versions = ClientConfig::builder_with_provider(provider).with_safe_default_protocol_versions().map_err(invalid_certificate)?;
    let mut config = versions.dangerous().with_custom_certificate_verifier(Arc::new(verifier)).with_no_client_auth();
    config.resumption = Resumption::disabled();
    Ok(config)
}

async fn connect(addresses: &[SocketAddr]) -> io::Result<TcpStream> {
    const ATTEMPT_DELAY: Duration = Duration::from_millis(250);
    let (preferred, other) = addresses.iter().copied().partition::<Vec<_>, _>(|address| addresses.first().is_some_and(|first| first.is_ipv6() == address.is_ipv6()));
    let mut pending_addresses = preferred.into_iter().interleave(other);
    let (mut attempts, mut last_error) = (FuturesUnordered::new(), io::ErrorKind::AddrNotAvailable.into());
    loop {
        attempts.extend(pending_addresses.next().map(TcpStream::connect));
        match timeout(ATTEMPT_DELAY, attempts.next()).await {
            Ok(Some(Ok(stream))) => break Ok(stream),
            Ok(Some(Err(source))) => last_error = source,
            Ok(None) => break Err(last_error),
            Err(_) => {}
        }
    }
}

fn certificate_expiry(certificate: impl AsRef<[u8]>) -> Option<Timestamp> {
    Timestamp::from_duration(Certificate::from_der(certificate.as_ref()).ok()?.tbs_certificate().validity().not_after.to_unix_duration().try_into().ok()?).ok()
}
