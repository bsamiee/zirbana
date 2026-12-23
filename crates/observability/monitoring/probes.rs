use core::error::Error;
use core::fmt;
use core::iter::successors;
use core::ops::RangeInclusive;
use core::time::Duration;

use futures::stream::{self, Stream};
use jiff::Timestamp;
use reqwest::header::HeaderMap;
use reqwest::redirect::Policy;
use reqwest::{Certificate, Client, Method, Response, StatusCode, Url};
use serde::{Serialize, Serializer};
use tokio::time::{Instant, sleep};
use url::Position;

use crate::objectives::Interval;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Probe<'name> {
    pub identity: ProbeIdentity<'name>,
    pub endpoint: Url,
    pub method: Method,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
    pub certificates: Vec<Certificate>,
    pub expected: RangeInclusive<StatusCode>,
    pub interval: Duration,
    pub timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProbeIdentity<'name> {
    pub namespace: &'name str,
    pub environment: &'name str,
    pub name: &'name str,
    pub location: &'name str,
}

#[derive(Debug, Serialize)]
pub struct Check<'name> {
    pub probe: ProbeIdentity<'name>,
    #[serde(serialize_with = "method_name")]
    pub method: Method,
    pub endpoint: String,
    pub started: Timestamp,
    pub observed: Timestamp,
    pub elapsed: Duration,
    #[serde(flatten, serialize_with = "response_summary")]
    pub response: reqwest::Result<Response>,
    pub failure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckResult {
    pub started: Timestamp,
    pub failure: Option<String>,
}

impl From<&Check<'_>> for CheckResult {
    fn from(check: &Check<'_>) -> Self { Self { started: check.started, failure: check.failure.clone() } }
}

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("a check interval must be longer than zero")]
    Interval,
    #[error("the expected HTTP status range is empty")]
    Status,
    #[error("a probe endpoint must use HTTP or HTTPS")]
    Endpoint,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHECKS]

impl<'name> Probe<'name> {
    #[must_use]
    pub fn new(identity: ProbeIdentity<'name>, endpoint: Url, interval: Duration) -> Self {
        Self {
            identity,
            endpoint,
            method: Method::GET,
            headers: HeaderMap::new(),
            body: Vec::new(),
            certificates: Vec::new(),
            expected: StatusCode::OK..=StatusCode::IM_USED,
            interval,
            timeout: interval,
        }
    }

    pub async fn check(&self) -> Result<Check<'name>, ProbeError> {
        self.interval()?;
        Ok(self.perform(Timestamp::now()).await)
    }

    pub fn checks(self) -> Result<impl Stream<Item = Check<'name>>, ProbeError> {
        let schedule = self.interval()?;
        Ok(stream::unfold((None, schedule, self), async |(last, interval, probe)| {
            let (index, started) = next_interval(interval, last).await;
            Some((probe.perform(started).await, (Some(index), interval, probe)))
        }))
    }

    fn interval(&self) -> Result<Interval, ProbeError> {
        (!self.expected.is_empty()).ok_or(ProbeError::Status)?;
        matches!(self.endpoint.scheme(), "http" | "https").ok_or(ProbeError::Endpoint)?;
        Interval::new(self.interval).ok_or(ProbeError::Interval)
    }

    async fn perform(&self, started: Timestamp) -> Check<'name> {
        let clock = Instant::now();
        let response = async {
            let client = Client::builder().redirect(Policy::none()).tls_certs_merge(self.certificates.iter().cloned()).build()?;
            let request = client.request(self.method.clone(), self.endpoint.clone()).headers(self.headers.clone()).body(self.body.clone());
            let mut response = request.timeout(self.timeout.min(self.interval)).send().await?;
            while self.expected.contains(&response.status()) && response.chunk().await?.is_some() {}
            Ok(response)
        }
        .await
        .map_err(reqwest::Error::without_url);
        let failure = match &response {
            Ok(response) => (!self.expected.contains(&response.status())).then(|| response.status().as_str().to_owned()),
            Err(error) => Some(error_type(error).to_owned()),
        };
        let endpoint = self.endpoint[..Position::AfterPath].to_owned();
        Check { probe: self.identity, method: self.method.clone(), endpoint, started, observed: Timestamp::now(), elapsed: clock.elapsed(), response, failure }
    }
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

// --- [PRESENTATION]

impl fmt::Display for Check<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.response {
            Ok(response) => write!(out, "{}", response.status()),
            Err(error) => write!(out, "{}", error_chain(error)),
        }
    }
}

fn method_name<S: Serializer>(method: &Method, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(method.as_str()) }

fn response_summary<S: Serializer>(response: &reqwest::Result<Response>, serializer: S) -> Result<S::Ok, S::Error> {
    match response {
        Ok(response) => serializer.collect_map([("status", response.status().as_u16())]),
        Err(error) => serializer.collect_map([("error", error_chain(error).to_string())]),
    }
}

fn error_chain(error: &reqwest::Error) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        write!(out, "{error}")?;
        successors(error.source(), |cause| (*cause).source()).try_for_each(|cause| write!(out, ": {cause}"))
    })
}

fn error_type(error: &reqwest::Error) -> &'static str {
    match error {
        _ if error.is_timeout() => "timeout",
        _ if error.is_dns() => "dns",
        _ if error.is_connect() => "connect",
        _ if error.is_redirect() => "redirect",
        _ if error.is_decode() || error.is_body() => "body",
        _ => "request",
    }
}
