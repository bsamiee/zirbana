use core::error::Error;
use core::net::IpAddr;
use core::{fmt, future::ready, iter, ops::RangeInclusive, str::FromStr, time::Duration};
use std::sync::{Arc, nonpoison::Mutex};
use std::{collections::BTreeMap, error::Report, io};

use futures::stream::{self, Stream};
use http::{Uri, status::InvalidStatusCode, uri::InvalidUri};
use http_body_util::BodyExt;
use hyper_util::client::legacy::connect::{HttpConnector, dns::Name};
use hyper_util::rt::TokioIo;
use jiff::Timestamp;
use reqwest::header::{CONTENT_TYPE, HeaderMap};
use reqwest::{Body, Client, Method, Response, StatusCode, Url, tls::TlsInfo};
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use strum::IntoEnumIterator;
use tokio::net::{TcpStream, lookup_host};
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{self, ClientConfig};
use tonic::{Code, Status};
use tonic_health::pb::HealthCheckRequest;
use tonic_health::pb::health_check_response::ServingStatus;
use tonic_health::pb::health_client::HealthClient;
use tower::{ServiceExt, service_fn};
use url::{Host, Position};

use self::connections::{http_client, tls_config, validity};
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
                let origin = endpoint.as_str().parse().map_err(|source: InvalidUri| InvalidSetting::new("endpoint", source.to_string()))?;
                (shown(&endpoint), Connection::Grpc { client, origin, service })
            }
            Target::Tcp(address) => (format!("tcp://{address}"), Connection::Stream { address, secured: None }),
            Target::Tls(address) => {
                let name = ServerName::try_from(address.host.to_string().trim_matches(['[', ']']).to_owned()).map_err(|source| InvalidSetting::new("endpoint", source.to_string()))?;
                (format!("tls://{address}"), Connection::Stream { address, secured: Some((Arc::new(tls_config(certificates, &[])?), name)) })
            }
        };
        Ok(Self { identity, endpoint, connection, interval: interval.try_into()?, timeout: interval })
    }

    pub fn timeout(self, limit: Duration) -> Self { Self { timeout: limit.min(self.timeout), ..self } }

    pub async fn check(&self) -> Check<'name> {
        let clock = Instant::now();
        let check = Mutex::new(Check { probe: self.identity, endpoint: self.endpoint.clone(), started: Timestamp::now(), .. });
        let expired = |_| Err(Failure { kind: FailureKind::Timeout, message: format!("no complete answer within {}", format_duration(self.timeout)) });
        let failure = timeout(self.timeout, self.connection.attempt(&check)).await.unwrap_or_else(expired).err();
        Check { elapsed: clock.elapsed(), failure, ..check.into_inner() }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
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

impl Target {
    pub fn with_any_answer(self) -> Self {
        match self {
            Self::Http(request) => Self::Http(HttpRequest { expected: StatusCode::OK..=StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, answer_limit: 0, ..request }),
            Self::Grpc { .. } | Self::Tcp(_) | Self::Tls(_) => self,
        }
    }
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
            "grpc" | "grpcs" => {
                let endpoint = format!("{}{}", url.scheme().replace("grpc", "http"), &url[Position::AfterScheme..Position::BeforePath]).parse();
                let service = Some(url.path().trim_matches('/')).filter(|service| !service.is_empty()).map(str::to_owned);
                Ok(Self::Grpc { endpoint: endpoint.map_err(|source: url::ParseError| InvalidSetting::new("endpoint", source.to_string()))?, service })
            }
            scheme => Err(InvalidSetting::new("endpoint", format!("uses {scheme}, where a probe reads http, https, grpc, grpcs, tcp or tls"))),
        }
    }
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

impl From<Url> for HttpRequest {
    fn from(endpoint: Url) -> Self { Self { endpoint, method: Method::GET, headers: HeaderMap::new(), body: Vec::new(), expected: StatusCode::OK..=StatusCode::IM_USED, answer_limit: 1024 * 1024 } }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{host}:{port}")]
pub struct Address {
    pub host: Host<String>,
    pub port: u16,
}

impl Address {
    async fn connect(&self) -> Result<TcpStream, Failure> {
        const ATTEMPT_DELAY: Duration = Duration::from_millis(250);
        let server = format!("tcp://{self}").parse::<Uri>().map_err(|source| Failure::new(FailureKind::Request, source))?;
        let resolved = lookup_host(self.to_string()).await.map_err(|source| Failure::new(FailureKind::Dns, source))?.collect::<Vec<_>>();
        let mut connector = HttpConnector::new_with_resolver(service_fn(move |_: Name| ready(Ok::<_, io::Error>(resolved.clone().into_iter()))));
        connector.enforce_http(false);
        connector.set_connection_attempt_delay(Some(ATTEMPT_DELAY));
        connector.oneshot(server).await.map(TokioIo::into_inner).map_err(|source| Failure::new(FailureKind::Connect, source))
    }
}

#[derive(Debug, Clone)]
enum Connection {
    Http(Client, HttpRequest),
    Grpc { client: Client, origin: Uri, service: Option<String> },
    Stream { address: Address, secured: Option<(Arc<ClientConfig>, ServerName<'static>)> },
}

impl Connection {
    async fn attempt(&self, check: &Mutex<Check<'_>>) -> Result<(), Failure> {
        match self {
            Self::Http(client, request) => {
                check.lock().method = Some(request.method.to_string());
                let sending = client.request(request.method.clone(), request.endpoint.clone()).headers(request.headers.clone()).body(request.body.clone());
                let response = sending.send().await?;
                check.lock().answered(&response);
                request.judge(response).await
            }
            Self::Grpc { client, origin, service } => serving(client, origin, service.as_deref(), check).await,
            Self::Stream { address, secured } => {
                let stream = address.connect().await?;
                check.lock().peer = stream.peer_addr().ok().map(|peer| peer.ip());
                if let Some((config, name)) = secured {
                    let stream = TlsConnector::from(Arc::clone(config)).connect(name.clone(), stream).await.map_err(|source| Failure::new(FailureKind::Tls, source))?;
                    check.lock().certificate = stream.get_ref().1.peer_certificates().and_then(<[_]>::first).and_then(validity);
                }
                Ok(())
            }
        }
    }
}

// --- [RESULTS]

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct Check<'name> {
    pub probe: ProbeIdentity<'name>,
    pub endpoint: String,
    #[schemars(with = "String")]
    pub started: Timestamp,
    pub elapsed: Duration = Duration::ZERO,
    pub method: Option<String> = None,
    pub status: Option<u16> = None,
    pub peer: Option<IpAddr> = None,
    pub certificate: Option<Validity> = None,
    pub failure: Option<Failure> = None,
}

impl Check<'_> {
    fn answered(&mut self, response: &Response) {
        self.status = Some(response.status().as_u16());
        self.peer = response.remote_addr().map(|peer| peer.ip());
        self.certificate = response.extensions().get::<TlsInfo>().and_then(TlsInfo::peer_certificate).and_then(validity);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Validity {
    #[schemars(with = "String")]
    pub from: Timestamp,
    #[schemars(with = "String")]
    pub until: Timestamp,
}

impl Validity {
    pub fn left(&self, at: Timestamp) -> f64 { (self.until.duration_since(at).as_secs_f64() / self.until.duration_since(self.from).as_secs_f64()).clamp(0.0, 1.0) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    #[serde(with = "jiff::fmt::serde::timestamp::nanosecond::required")]
    pub started: Timestamp,
    pub requests: u64,
    pub failed: u64,
    pub failure: Option<FailureKind>,
    #[serde(skip)]
    pub is_imported: bool,
}

impl CheckResult {
    pub fn probe(started: Timestamp, failure: Option<FailureKind>) -> Self { Self { started, requests: 1, failed: failure.is_some().into(), failure, is_imported: false } }

    pub fn requests(started: Timestamp, traffic: &Traffic, within: Option<Duration>) -> Option<Self> {
        let Outcomes { succeeded, failed, .. } = traffic.outcomes.known()?;
        let late = within.map_or(0, |within| traffic.latencies.count() - traffic.latencies.within(within.as_secs_f64()).start());
        let failure = (failed + late > 0).then_some(if late > failed { FailureKind::Late } else { FailureKind::Failed });
        Some(Self { started, requests: succeeded + failed, failed: failed + late, failure, is_imported: false })
    }
}

impl From<&Check<'_>> for CheckResult {
    fn from(check: &Check<'_>) -> Self { Self::probe(check.started, check.failure.as_ref().map(|failure| failure.kind)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error, schemars::JsonSchema)]
#[error("failed {kind} · {message}")]
pub struct Failure {
    #[schemars(with = "String")]
    pub kind: FailureKind,
    pub message: String,
}

impl Failure {
    fn new(kind: FailureKind, source: impl Error) -> Self { Self { kind, message: Report::new(source).to_string() } }
}

impl From<reqwest::Error> for Failure {
    fn from(source: reqwest::Error) -> Self {
        let mut causes = iter::successors(source.source(), |&cause| cause.source());
        let is_handshake = causes.any(|cause| cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref).is_some_and(|inner| inner.is::<io::Error>() || inner.is::<rustls::Error>()));
        let kind = match &source {
            _ if source.is_dns() => FailureKind::Dns,
            _ if source.is_connect() && is_handshake => FailureKind::Tls,
            _ if source.is_connect() => FailureKind::Connect,
            _ if source.is_decode() || source.is_body() => FailureKind::Body,
            _ => FailureKind::Request,
        };
        Self::new(kind, source.without_url())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, DeserializeFromStr, derive_more::Display, strum::EnumIter)]
#[display(rename_all = "kebab-case")]
pub enum FailureKind {
    #[display("{}", _0.as_str())]
    Status(StatusCode),
    NotServing,
    UnknownService,
    Refused,
    Timeout,
    Dns,
    Connect,
    Tls,
    Request,
    Body,
    Failed,
    Late,
}

impl FromStr for FailureKind {
    type Err = InvalidStatusCode;

    fn from_str(text: &str) -> Result<Self, Self::Err> { Self::iter().find(|kind| kind.to_string() == text).map_or_else(|| text.parse().map(Self::Status), Ok) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn serving(client: &Client, origin: &Uri, service: Option<&str>, check: &Mutex<Check<'_>>) -> Result<(), Failure> {
    let transport = service_fn(async move |request: http::Request<tonic::body::Body>| {
        let (parts, message) = request.into_parts();
        let message = message.collect().await.map_err(|source| Failure::new(FailureKind::Request, source))?.to_bytes();
        let response = client.execute(http::Request::from_parts(parts, message).try_into()?).await?;
        check.lock().answered(&response);
        let status = response.status();
        (status == StatusCode::OK).ok_or_else(|| Failure { kind: FailureKind::Status(status), message: status.to_string() })?;
        Ok::<_, Failure>(http::Response::<Body>::from(response))
    });
    let request = HealthCheckRequest { service: service.unwrap_or_default().to_owned() };
    let health = HealthClient::with_origin(transport, origin.clone()).check(request).await.map(|reply| reply.get_ref().status());
    let refused = |kind, status: &Status| Err(Failure { kind, message: format!("{}: {}", status.code(), status.message()) });
    match &health {
        Ok(ServingStatus::Serving) => Ok(()),
        Ok(status @ (ServingStatus::Unknown | ServingStatus::NotServing | ServingStatus::ServiceUnknown)) => Err(Failure { kind: FailureKind::NotServing, message: status.as_str_name().to_owned() }),
        Err(status) => match (status.code(), status.source().and_then(|source| source.downcast_ref::<Failure>())) {
            (_, Some(failure)) => Err(failure.clone()),
            (Code::Unimplemented, None) if service.is_none() => Ok(()),
            (Code::NotFound, None) => refused(FailureKind::UnknownService, status),
            (_, None) => refused(FailureKind::Refused, status),
        },
    }
}
