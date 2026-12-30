use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use http::StatusCode;

use super::configuration::{Health, Mode, Routes, Section, Server};
use super::routes::{Endpoint, Protocol};
use super::{Host, Proxy, RouteError, poll_until};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROBES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expected {
    Success,
    Answer,
    Status(StatusCode),
}

impl Expected {
    #[must_use]
    pub fn accepts(self, status: StatusCode) -> bool {
        match self {
            Self::Success => status.is_success() || status.is_redirection(),
            Self::Answer => Self::Success.accepts(status) || (status.is_client_error() && !matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS)),
            Self::Status(expected) => status == expected,
        }
    }

    fn includes(self, other: Self) -> bool { [Self::Answer, other].contains(&self) }

    fn after(self, status: StatusCode) -> Self {
        match self {
            Self::Answer if status.is_client_error() => Self::Status(status),
            Self::Answer => Self::Success,
            Self::Success | Self::Status(_) => self,
        }
    }

    const fn status(self) -> Option<u16> {
        match self {
            Self::Success | Self::Answer => None,
            Self::Status(status) => Some(status.as_u16()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    Http { path: String, expected: Expected },
    Grpc { service: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Connection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe<Kind> {
    pub check: Kind,
    pub interval: Duration,
    pub timeout: Duration,
}

impl Probe<Check> {
    pub(super) fn inquiry(&self, hostname: Option<&str>) -> Inquiry {
        let health = Health { interval: self.interval, timeout: self.timeout, follow_redirects: Some(false), ..Health::default() };
        match &self.check {
            Check::Http { path, expected } => {
                let health = Health { mode: Some(Mode::Http), path: Some(path.clone()), hostname: hostname.map(str::to_owned), ..health };
                Inquiry { health, expected: *expected, service: None }
            }
            Check::Grpc { service } => Inquiry { health: Health { mode: Some(Mode::Grpc), ..health }, expected: Expected::Success, service: service.clone() },
        }
    }
}

impl Probe<Connection> {
    pub(super) fn inquiry(&self) -> Inquiry { Inquiry { health: Health { interval: self.interval, timeout: self.timeout, ..Health::default() }, expected: Expected::Success, service: None } }
}

// --- [REQUESTS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Question {
    #[display(" at {}{path}", hostname.as_deref().unwrap_or_default())]
    Http { protocol: Protocol, hostname: Option<String>, path: String },
    #[display(" by gRPC, asked for {service:?}")]
    Grpc { service: String },
    #[display("")]
    Connection,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{endpoint}{question}")]
pub struct HealthRequest {
    pub endpoint: Endpoint,
    pub question: Question,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("backend {request} is not ready: {reason}")]
pub struct UnreadyBackend {
    pub request: HealthRequest,
    pub reason: Unreadiness,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Unreadiness {
    #[display("it answered HTTP {_0}")]
    Status(StatusCode),
    #[display("{_0}")]
    Unanswered(String),
    #[display("Traefik reports it as {}", _0.as_deref().unwrap_or("not loaded"))]
    Reported(Option<String>),
}

#[derive(Debug)]
pub(super) struct Inquiry {
    health: Health,
    expected: Expected,
    service: Option<String>,
}

impl Inquiry {
    pub(super) fn requests(&self, server: &Server, endpoint: &Endpoint) -> impl Iterator<Item = HealthRequest> {
        let own = self.health.request(server, endpoint.clone());
        let named = self.service.clone().map(|service| HealthRequest { question: Question::Grpc { service }, ..own.clone() });
        iter::once(own).chain(named)
    }

    pub(super) fn outcome(&self, mut requests: impl Iterator<Item = HealthRequest>, answers: &Answers) -> Result<Expected, Box<UnreadyBackend>> {
        requests.try_fold(self.expected, |expected, request| answers.judged(request, expected))
    }

    pub(super) fn health(&self, expected: Expected) -> Health { Health { status: expected.status(), ..self.health.clone() } }

    pub(super) fn assumed(&self) -> Health { self.health(self.expected) }

    pub(super) fn known<'health>(&self, former: Option<&'health Health>) -> Option<&'health Health> {
        former.filter(|health| self.expected.includes(health.expected()) && self.health(health.expected()) == health.regular())
    }
}

#[derive(Debug, Default)]
pub(super) struct Answers(BTreeMap<HealthRequest, Result<StatusCode, String>>);

impl Answers {
    pub(super) fn judged(&self, request: HealthRequest, expected: Expected) -> Result<Expected, Box<UnreadyBackend>> {
        let reason = match self.0.get(&request) {
            Some(Ok(status)) if expected.accepts(*status) => return Ok(expected.after(*status)),
            Some(Ok(status)) => Unreadiness::Status(*status),
            Some(Err(reason)) => Unreadiness::Unanswered(reason.clone()),
            None => Unreadiness::Unanswered("the host of the proxy gave no answer about it".to_owned()),
        };
        Err(Box::new(UnreadyBackend { request, reason }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Health {
    pub(super) fn expected(&self) -> Expected { self.status.and_then(|status| StatusCode::from_u16(status).ok()).map_or(Expected::Success, Expected::Status) }

    pub(super) fn request(&self, server: &Server, endpoint: Endpoint) -> HealthRequest {
        let question = match (server, self.mode) {
            (Server::Tcp { .. }, _) => Question::Connection,
            (Server::Http { .. }, Some(Mode::Grpc)) => Question::Grpc { service: String::new() },
            (Server::Http { url }, Some(Mode::Http) | None) => {
                let protocol = match url.split_once(':') {
                    Some(("h2c", _)) => Protocol::Http2,
                    _ => Protocol::Http1,
                };
                Question::Http { protocol, hostname: self.hostname.clone(), path: self.path.clone().unwrap_or_default() }
            }
        };
        HealthRequest { endpoint, question, timeout: self.timeout }
    }
}

impl<H: Host> Proxy<H> {
    pub(super) async fn ask(&self, requests: impl IntoIterator<Item = HealthRequest>) -> Result<Answers, RouteError> {
        let requests = requests.into_iter().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        if requests.is_empty() {
            return Ok(Answers::default());
        }
        let answers = self.host.check(&requests).await?;
        Ok(Answers(iter::zip(requests, answers).collect()))
    }

    pub(super) async fn wait_healthy(&self, routes: &[&Routes], within: Duration) -> Result<(), RouteError> {
        let monitored = routes.iter().flat_map(|routes| [&routes.http, &routes.tcp]).flat_map(Section::monitored);
        let targets = monitored.filter_map(|(_, server, health)| Some((health.request(server, server.endpoint()?), health.expected()))).collect::<Vec<_>>();
        let observe = async || {
            let loaded = self.loaded().await?;
            let unhealthy = routes.iter().flat_map(|routes| loaded.unhealthy(routes)).collect::<Vec<_>>();
            if !unhealthy.is_empty() {
                return Ok(unhealthy);
            }
            let answers = self.ask(targets.iter().map(|(request, _)| request.clone())).await?;
            Ok::<_, RouteError>(targets.iter().filter_map(|(request, expected)| answers.judged(request.clone(), *expected).err()).map(|unready| *unready).collect())
        };
        let unready = poll_until(within, observe, Vec::is_empty).await?;
        unready.is_empty().ok_or(RouteError::Unready(unready))
    }
}
