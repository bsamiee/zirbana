use core::{fmt, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as};

use super::routes::{Endpoint, Protocol};
use super::{Host, Proxy, RouteError};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Expected {
    Success,
    Answer,
    Status(#[serde_as(as = "TryFromInto<u16>")] StatusCode),
}

impl Expected {
    pub(super) fn accepts(self, status: StatusCode) -> bool {
        match self {
            Self::Success => status.is_success() || status.is_redirection(),
            Self::Answer => Self::Success.accepts(status) || (status.is_client_error() && !matches!(status, StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS)),
            Self::Status(expected) => status == expected,
        }
    }

    pub(super) fn held(self, answer: StatusCode) -> Option<Self> {
        self.accepts(answer).then_some(match self {
            Self::Answer if answer.is_client_error() => Self::Status(answer),
            Self::Answer | Self::Success => Self::Success,
            Self::Status(_) => self,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Check {
    Http { path: String, expected: Expected },
    Grpc { service: Option<String> },
    Connection,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub check: Check,
    pub interval: Duration,
    pub timeout: Duration,
}

impl Probe {
    pub(super) const fn expected(&self) -> Expected {
        match self.check {
            Check::Http { expected, .. } => expected,
            Check::Grpc { .. } | Check::Connection => Expected::Success,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HealthRequest {
    pub hostname: Option<String>,
    pub endpoint: Endpoint,
    pub protocol: Protocol,
    pub probe: Probe,
}

impl fmt::Display for HealthRequest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { hostname, endpoint, probe, .. } = self;
        match &probe.check {
            Check::Http { path, .. } => write!(out, "{endpoint} at {}{path}", hostname.as_deref().unwrap_or_default()),
            Check::Grpc { service } => write!(out, "{endpoint} by gRPC, asked for {}", service.as_deref().unwrap_or("the whole server")),
            Check::Connection => endpoint.fmt(out),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Host> Proxy<H> {
    pub(super) async fn ask(&self, requests: impl IntoIterator<Item = HealthRequest>) -> Result<BTreeMap<HealthRequest, Result<StatusCode, String>>, RouteError> {
        let requests = requests.into_iter().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        if requests.is_empty() {
            return Ok(BTreeMap::new());
        }
        let answers = self.host.check(&requests).await?.into_iter().chain(iter::repeat(Err("the host of the proxy gave no answer about it".to_owned())));
        Ok(iter::zip(requests, answers).collect())
    }
}
