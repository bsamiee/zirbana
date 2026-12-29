use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use http::StatusCode;
use itertools::{Either, Itertools};

use super::configuration::{Health, Routes};
use super::routes::{Endpoint, Route};
use super::{Host, Proxy, RouteError, poll_until};

// --- [TYPES] ---------------------------------------------------------------------------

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    pub path: String,
    pub interval: Duration,
    pub timeout: Duration,
    pub expected: Expected = Expected::Success,
}

impl Probe {
    fn confirmed(&self, health: &Health) -> Option<Expected> { Some(health.expected()).filter(|expected| self.path == health.path && self.expected.includes(*expected)) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{endpoint} at {}{path}", hostname.as_deref().unwrap_or_default())]
pub struct HealthRequest {
    pub endpoint: Endpoint,
    pub hostname: Option<String>,
    pub path: String,
    pub timeout: Duration,
}

impl HealthRequest {
    #[must_use]
    pub fn url(&self) -> String { format!("http://{}{}", self.endpoint, self.path) }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    pub(super) async fn verify<'route>(&self, mut routes: Vec<Route<'route>>, verified: Option<&Routes>) -> Result<Vec<Route<'route>>, H::Error> {
        let probes = routes.iter_mut().flat_map(|route| {
            let (name, hostname) = (route.name(), route.hostname());
            route.backends.iter_mut().filter_map(move |backend| Some((name.clone(), hostname.clone(), &backend.endpoint, backend.probe.as_mut()?)))
        });
        let known = |name: &str, endpoint: &Endpoint, probe: &Probe| verified?.health(name, endpoint).and_then(|health| probe.confirmed(health));
        let (confirmed, open): (Vec<_>, Vec<_>) = probes.partition_map(|(name, hostname, endpoint, probe)| match known(&name, endpoint, probe) {
            Some(expected) => Either::Left((probe, expected)),
            None => {
                let request = HealthRequest { endpoint: endpoint.clone(), hostname, path: probe.path.clone(), timeout: probe.timeout };
                Either::Right((request, probe))
            }
        });
        let answers = self.answers(open.iter().map(|(request, _)| request.clone())).await?;
        let (answered, unready): (Vec<_>, Vec<_>) = open.into_iter().partition_map(|(request, probe)| match judged(probe.expected, answers.get(&request)) {
            Ok(expected) => Either::Left((probe, expected)),
            Err(reason) => Either::Right(UnreadyBackend { request, reason }),
        });
        unready.is_empty().ok_or(RouteError::Unready(unready))?;
        iter::chain(confirmed, answered).for_each(|(probe, expected)| probe.expected = expected);
        Ok(routes)
    }

    pub(super) async fn wait_healthy(&self, routes: &[&Routes], within: Duration) -> Result<(), H::Error> {
        let targets = routes.iter().flat_map(|routes| routes.targets()).map(|(_, endpoint, health)| (health.request(endpoint), health.expected())).collect::<Vec<_>>();
        let observe = async || {
            let loaded = self.loaded().await?;
            let unhealthy = routes.iter().flat_map(|routes| loaded.unhealthy(routes)).collect::<Vec<_>>();
            match unhealthy.as_slice() {
                [] => {
                    let answers = self.answers(targets.iter().map(|(request, _)| request.clone())).await?;
                    let judging = targets.iter().filter_map(|(request, expected)| Some(UnreadyBackend { request: request.clone(), reason: judged(*expected, answers.get(request)).err()? }));
                    Ok::<_, H::Error>(judging.collect())
                }
                _ => Ok(unhealthy),
            }
        };
        let unready = poll_until(within, observe, Vec::is_empty).await?;
        Ok(unready.is_empty().ok_or(RouteError::Unready(unready))?)
    }

    async fn answers(&self, requests: impl IntoIterator<Item = HealthRequest>) -> Result<BTreeMap<HealthRequest, Result<StatusCode, String>>, H::Error> {
        let requests = requests.into_iter().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        if requests.is_empty() {
            return Ok(BTreeMap::new());
        }
        let answers = self.host.check(&requests).await?;
        Ok(iter::zip(requests, answers).collect())
    }
}

fn judged(expected: Expected, answer: Option<&Result<StatusCode, String>>) -> Result<Expected, Unreadiness> {
    match answer {
        Some(Ok(status)) if expected.accepts(*status) => Ok(expected.after(*status)),
        Some(Ok(status)) => Err(Unreadiness::Status(*status)),
        Some(Err(reason)) => Err(Unreadiness::Unanswered(reason.clone())),
        None => Err(Unreadiness::Unanswered("nobody asked it".to_owned())),
    }
}
