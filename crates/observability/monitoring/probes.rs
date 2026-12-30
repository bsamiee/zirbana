use core::error::Error;
use core::net::IpAddr;
use core::{fmt, iter, ops::RangeInclusive, str::FromStr, time::Duration};
use std::sync::{Arc, OnceLock};
use std::{collections::BTreeMap, error::Report, io};

use futures::stream::{self, Stream};
use http_body_util::BodyExt;
use jiff::Timestamp;
use reqwest::header::{CONTENT_TYPE, HeaderMap};
use reqwest::{Body, Client, Method, Response, StatusCode, Url, tls::TlsInfo};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig};
use tonic::{Code, Status};
use tonic_health::pb::HealthCheckRequest;
use tonic_health::pb::health_check_response::ServingStatus;
use tonic_health::pb::health_client::HealthClient;
use tower::service_fn;
use url::{Host, Position};

use self::connections::{connect, http_client, tls_config, validity};
use crate::InvalidSetting;
use crate::alerts::format_duration;
use crate::comparison::{Outcomes, Traffic};
use crate::schedules::Interval;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod connections;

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

impl From<ProbeIdentity<'_>> for BTreeMap<String, String> {
    fn from(ProbeIdentity { namespace, environment, name, location }: ProbeIdentity<'_>) -> Self {
        [("namespace", namespace), ("environment", environment), ("name", name), ("location", location)].map(|(key, value)| (key.to_owned(), value.to_owned())).into()
    }
}

// --- [TARGETS]

#[derive(Debug, Clone)]
pub enum Target {
    Http(HttpRequest),
    Grpc { endpoint: Url, service: Option<String> },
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
    Grpc { client: Client, origin: http::Uri, service: Option<String> },
    Tcp(Address),
    Tls { address: Address, config: Arc<ClientConfig>, name: ServerName<'static> },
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

// --- [RESULTS]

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
    pub certificate: Option<Validity> = None,
    pub failure: Option<Failure> = None,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Validity {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub from: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
}

impl Validity {
    #[must_use]
    pub fn left(&self, at: Timestamp) -> f64 { (self.until.duration_since(at).as_secs_f64() / self.until.duration_since(self.from).as_secs_f64()).clamp(0.0, 1.0) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckResult {
    pub started: Timestamp,
    pub requests: u64,
    pub failed: u64,
    pub failure: Option<FailureKind>,
}

impl CheckResult {
    #[must_use]
    pub fn probe(started: Timestamp, failure: Option<FailureKind>) -> Self { Self { started, requests: 1, failed: failure.is_some().into(), failure } }

    #[must_use]
    pub fn requests(started: Timestamp, traffic: &Traffic, within: Option<Duration>) -> Option<Self> {
        let Outcomes { succeeded, failed } = traffic.outcomes?;
        let late = within.map_or(0, |within| traffic.slower(within));
        let failure = (failed + late > 0).then_some(FailureKind::Request(if late > failed { RequestFailure::Late } else { RequestFailure::Failed }));
        Some(Self { started, requests: succeeded + failed, failed: failed + late, failure })
    }
}

impl From<&Check<'_>> for CheckResult {
    fn from(check: &Check<'_>) -> Self { Self::probe(check.started, check.failure.as_ref().map(|failure| failure.kind)) }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("failed {kind} · {message}")]
pub struct Failure {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub kind: FailureKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum FailureKind {
    #[display("{}", _0.as_str())]
    Status(StatusCode),
    Health(HealthFailure),
    Transport(TransportFailure),
    Request(RequestFailure),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "kebab-case")]
pub enum HealthFailure {
    NotServing,
    UnknownService,
    Refused,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum RequestFailure {
    Failed,
    Late,
}

impl FromStr for FailureKind {
    type Err = strum::ParseError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let network = text.parse().map(Self::Status).or_else(|_| text.parse().map(Self::Health)).or_else(|_| text.parse().map(Self::Transport));
        network.or_else(|_| text.parse().map(Self::Request))
    }
}

impl Serialize for FailureKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(self) }
}

impl<'de> Deserialize<'de> for FailureKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { String::deserialize(deserializer)?.parse().map_err(de::Error::custom) }
}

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
        let Self { probe, endpoint, started, elapsed, method, status, certificate, failure, .. } = self;
        write!(out, "{started} · {}{endpoint} · {} · {:.3}s", method.as_ref().map_or_default(|method| format!("{method} ")), probe.location, elapsed.as_secs_f64())?;
        status.iter().try_for_each(|status| write!(out, " · {status}"))?;
        certificate.iter().try_for_each(|validity| write!(out, " · certificate expires {}", validity.until))?;
        failure.iter().try_for_each(|failure| write!(out, " · {failure}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROBES]

impl<'name> Probe<'name> {
    pub fn new(identity: ProbeIdentity<'name>, target: Target, certificates: &[CertificateDer<'static>], interval: Duration) -> Result<Self, InvalidSetting> {
        let shown = |endpoint: &Url| format!("{}{}", &endpoint[..Position::BeforeUsername], &endpoint[Position::BeforeHost..Position::AfterPath]);
        let (endpoint, connection) = match target {
            Target::Http(request) => {
                (!request.expected.is_empty()).ok_or_else(|| InvalidSetting::new("status", "names no HTTP status"))?;
                let client = http_client("endpoint", &request.endpoint, certificates, &[], |client| client.pool_max_idle_per_host(0).tls_info(true))?;
                (shown(&request.endpoint), Connection::Http(client, request))
            }
            Target::Grpc { endpoint, service } => {
                let client = http_client("endpoint", &endpoint, certificates, &[b"h2"], |client| client.pool_max_idle_per_host(0).tls_info(true).http2_prior_knowledge())?;
                let origin = endpoint.as_str().parse().map_err(|source: http::uri::InvalidUri| InvalidSetting::new("endpoint", source.to_string()))?;
                (shown(&endpoint), Connection::Grpc { client, origin, service })
            }
            Target::Tcp(address) => (format!("tcp://{address}"), Connection::Tcp(address)),
            Target::Tls(address) => {
                let name = ServerName::try_from(address.host.to_string().trim_matches(['[', ']']).to_owned()).map_err(|source| InvalidSetting::new("endpoint", source.to_string()))?;
                (format!("tls://{address}"), Connection::Tls { config: Arc::new(tls_config(certificates, &[])?), address, name })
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

// --- [ATTEMPTS]

#[derive(Clone, Copy)]
struct Arrival {
    status: StatusCode,
    peer: Option<IpAddr>,
    certificate: Option<Validity>,
}

impl From<&Response> for Arrival {
    fn from(response: &Response) -> Self {
        let certificate = response.extensions().get::<TlsInfo>().and_then(TlsInfo::peer_certificate).and_then(validity);
        Self { status: response.status(), peer: response.remote_addr().map(|peer| peer.ip()), certificate }
    }
}

impl Check<'_> {
    const fn record(&mut self, Arrival { status, peer, certificate }: Arrival) {
        self.status = Some(status.as_u16());
        self.peer = peer;
        self.certificate = certificate;
    }
}

impl Connection {
    async fn attempt(&self, check: &mut Check<'_>) -> Result<(), Failure> {
        match self {
            Self::Http(client, request) => {
                check.method = Some(request.method.to_string());
                let sending = client.request(request.method.clone(), request.endpoint.clone()).headers(request.headers.clone()).body(request.body.clone());
                let response = sending.send().await?;
                check.record((&response).into());
                request.judge(response).await
            }
            Self::Grpc { client, origin, service } => serving(client, origin, service.as_deref(), check).await,
            Self::Tcp(address) => {
                let stream = address.connect().await?;
                check.peer = stream.peer_addr().ok().map(|peer| peer.ip());
                Ok(())
            }
            Self::Tls { address, config, name } => {
                let stream = address.connect().await?;
                check.peer = stream.peer_addr().ok().map(|peer| peer.ip());
                let secured = TlsConnector::from(Arc::clone(config)).connect(name.clone(), stream).await.map_err(|source| Failure::new(TransportFailure::Tls, source))?;
                check.certificate = secured.get_ref().1.peer_certificates().and_then(<[_]>::first).and_then(validity);
                Ok(())
            }
        }
    }
}

impl Address {
    async fn connect(&self) -> Result<TcpStream, Failure> {
        let addresses = lookup_host(self.to_string()).await.map_err(|source| Failure::new(TransportFailure::Dns, source))?.collect::<Vec<_>>();
        connect(&addresses).await.map_err(|source| Failure::new(TransportFailure::Connect, source))
    }
}

impl HttpRequest {
    async fn judge(&self, mut response: Response) -> Result<(), Failure> {
        let status = response.status();
        self.expected.contains(&status).ok_or_else(|| Failure { kind: FailureKind::Status(status), message: status.to_string() })?;
        let media = response.headers().get(CONTENT_TYPE).and_then(|header| header.to_str().ok()).and_then(|text| text.split(';').next());
        let is_event_stream = media.is_some_and(|name| name.trim().eq_ignore_ascii_case("text/event-stream"));
        let mut read = 0;
        while !is_event_stream
            && read < self.answer_limit
            && let Some(part) = response.chunk().await?
        {
            read += part.len();
        }
        Ok(())
    }
}

async fn serving(client: &Client, origin: &http::Uri, service: Option<&str>, check: &mut Check<'_>) -> Result<(), Failure> {
    let arrival = &OnceLock::new();
    let transport = service_fn(async move |request: http::Request<tonic::body::Body>| {
        let (parts, message) = request.into_parts();
        let message = message.collect().await.map_err(|source| Failure::new(TransportFailure::Request, source))?.to_bytes();
        let response = client.execute(http::Request::from_parts(parts, message).try_into()?).await?;
        let Arrival { status, .. } = *arrival.get_or_init(|| Arrival::from(&response));
        (status == StatusCode::OK).ok_or_else(|| Failure { kind: FailureKind::Status(status), message: status.to_string() })?;
        Ok::<_, Failure>(http::Response::<Body>::from(response))
    });
    let request = HealthCheckRequest { service: service.unwrap_or_default().to_owned() };
    let health = HealthClient::with_origin(transport, origin.clone()).check(request).await.map(|reply| reply.get_ref().status());
    arrival.get().into_iter().for_each(|arrived| check.record(*arrived));
    let refused = |kind, status: &Status| Err(Failure { kind: FailureKind::Health(kind), message: format!("{}: {}", status.code(), status.message()) });
    match &health {
        Ok(ServingStatus::Serving) => Ok(()),
        Ok(status @ (ServingStatus::Unknown | ServingStatus::NotServing | ServingStatus::ServiceUnknown)) =>
            Err(Failure { kind: FailureKind::Health(HealthFailure::NotServing), message: status.as_str_name().to_owned() }),
        Err(status) => match (status.code(), status.source().and_then(|source| source.downcast_ref::<Failure>())) {
            (_, Some(failure)) => Err(failure.clone()),
            (Code::Unimplemented, None) if service.is_none() => Ok(()),
            (Code::NotFound, None) => refused(HealthFailure::UnknownService, status),
            (_, None) => refused(HealthFailure::Refused, status),
        },
    }
}
