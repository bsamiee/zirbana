use core::{convert::identity, fmt, ops::ControlFlow, time::Duration};

use itertools::{Either, Itertools};
use jiff::Timestamp;
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use reqwest::header::{CONTENT_TYPE, HeaderMap, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{FromRow, types::Text};
use tokio::time::{error::Elapsed, timeout};
use zirbana_telemetry::signals::retry_delay;

use super::{StoreError, UnixNanos};
use crate::InvalidSetting;
use crate::alerts::{AlertIdentity, Severity};
use crate::probes::http_client;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct Notification {
    pub delivery: String,
    pub occurrence: String,
    #[sqlx(try_from = "Text<Severity>")]
    pub severity: Severity,
    #[sqlx(flatten)]
    pub alert: AlertIdentity,
    pub firing: bool,
    #[sqlx(try_from = "UnixNanos")]
    pub since: Timestamp,
    #[sqlx(try_from = "UnixNanos")]
    pub through: Timestamp,
    #[sqlx(json)]
    pub evidence: serde_json::Value,
}

#[derive(derive_more::Debug)]
pub struct Receiver {
    #[debug(skip)]
    pub(super) endpoint: String,
    #[debug(skip)]
    transport: Transport,
    pub(super) timeout: Duration,
}

enum Transport {
    Webhook { http: Http, headers: HeaderMap },
    Slack(Http),
    PagerDuty { http: Http, routing_key: SecretString },
    Mail(Box<Mail>),
}

struct Http {
    client: Client,
    url: Url,
}

struct Mail {
    client: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    to: Mailbox,
}

// --- [FAILURES]

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeliveryError {
    #[error("send the alert request")]
    Request(#[source] reqwest::Error),
    #[error("the alert receiver returned HTTP {status}{}", reason.as_ref().map_or_default(|text| format!(" · {text}")))]
    Http { status: StatusCode, retry_after: Option<Duration>, reason: Option<String> },
    #[error("build the alert message")]
    Message(#[from] lettre::error::Error),
    #[error("send the alert by SMTP{}", .0.status().map_or_default(|status| format!(" · SMTP {status}")))]
    Smtp(#[from] smtp::Error),
    #[error("the alert receiver did not confirm acceptance before the deadline")]
    Timeout(#[from] Elapsed),
    #[error("could not record delivery outcome ‘{}’ · {source}", outcome.as_ref().map_or_else(Either::Left, Either::Right))]
    Record {
        outcome: Result<String, Box<Self>>,
        #[source]
        source: StoreError,
    },
}

impl From<reqwest::Error> for DeliveryError {
    fn from(source: reqwest::Error) -> Self { Self::Request(source.without_url()) }
}

pub(super) enum Disposition {
    Refused,
    Retryable { uncertain: bool, throttle: Option<Duration> },
}

impl DeliveryError {
    pub(super) fn disposition(&self) -> Disposition {
        match self {
            Self::Message(_) => Disposition::Refused,
            Self::Request(error) if error.is_builder() => Disposition::Refused,
            Self::Request(error) => Disposition::Retryable { uncertain: !(error.is_connect() || error.is_dns()), throttle: None },
            Self::Http { status, retry_after, .. } => match *status {
                StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT | StatusCode::TOO_EARLY => Disposition::Retryable { uncertain: false, throttle: *retry_after },
                StatusCode::TOO_MANY_REQUESTS => Disposition::Retryable { uncertain: false, throttle: Some(retry_after.unwrap_or_default()) },
                status if status.is_client_error() => Disposition::Refused,
                status => Disposition::Retryable { uncertain: status.is_server_error() || status.is_success(), throttle: *retry_after },
            },
            Self::Smtp(error) if error.is_permanent() => Disposition::Refused,
            Self::Smtp(error) => Disposition::Retryable { uncertain: error.status().is_none(), throttle: None },
            Self::Timeout(_) | Self::Record { .. } => Disposition::Retryable { uncertain: true, throttle: None },
        }
    }
}

// --- [RECEIVERS]

impl Receiver {
    pub fn webhook(endpoint: Url, headers: HeaderMap, timeout: Duration) -> Result<Self, InvalidSetting> {
        Ok(Self { endpoint: fingerprint(["webhook", endpoint.as_str()]), transport: Transport::Webhook { http: Http::new(endpoint)?, headers }, timeout })
    }

    pub fn slack(endpoint: Url, timeout: Duration) -> Result<Self, InvalidSetting> {
        Ok(Self { endpoint: fingerprint(["slack", endpoint.as_str()]), transport: Transport::Slack(Http::new(endpoint)?), timeout })
    }

    pub fn pagerduty(endpoint: Option<Url>, routing_key: SecretString, timeout: Duration) -> Result<Self, InvalidSetting> {
        let endpoint = endpoint.map_or_else(|| "https://events.pagerduty.com/v2/enqueue".parse(), Ok).map_err(|error| InvalidSetting::new("PagerDuty endpoint", error.to_string()))?;
        Ok(Self { endpoint: fingerprint(["pagerduty", routing_key.expose_secret(), endpoint.as_str()]), transport: Transport::PagerDuty { http: Http::new(endpoint)?, routing_key }, timeout })
    }

    pub fn mail(relay: &SecretString, from: &str, to: &str, timeout: Duration) -> Result<Self, InvalidSetting> {
        let relay = AsyncSmtpTransport::<Tokio1Executor>::from_url(relay.expose_secret()).map_err(|_| InvalidSetting::new("mail relay", "requires an SMTP connection URL"))?;
        let mailbox = |text: &str, setting| text.parse::<Mailbox>().map_err(|_| InvalidSetting::new(setting, "requires a mailbox address"));
        let mail = Mail { client: relay.timeout(Some(timeout)).build(), from: mailbox(from, "mail sender")?, to: mailbox(to, "mail recipient")? };
        Ok(Self { endpoint: fingerprint(["smtp", mail.from.email.as_ref(), mail.to.email.as_ref()]), transport: Transport::Mail(Box::new(mail)), timeout })
    }

    pub(super) const fn deduplicates(&self) -> bool {
        match self.transport {
            Transport::Webhook { .. } | Transport::PagerDuty { .. } | Transport::Mail(_) => true,
            Transport::Slack(_) => false,
        }
    }

    pub(super) async fn send(&self, notification: &Notification, completed_parts: u32) -> Result<ControlFlow<String, String>, DeliveryError> {
        timeout(self.timeout, self.transport.send(notification, completed_parts)).await?
    }
}

impl Transport {
    async fn send(&self, notification: &Notification, completed_parts: u32) -> Result<ControlFlow<String, String>, DeliveryError> {
        let receipt = match self {
            Self::Webhook { http, headers } => {
                let request = http.post().header("idempotency-key", &notification.delivery).headers(headers.clone()).json(notification);
                accepted(request).await?.status().to_string()
            }
            Self::Slack(http) => {
                let parts = notification.slack_parts();
                let mut remaining = parts.iter().skip(completed_parts as usize);
                let request = http.post().json(&json!({ "text": remaining.next(), "mrkdwn": false, "unfurl_links": false, "unfurl_media": false }));
                let receipt = confirmed(request, StatusCode::OK, |reply| (reply.trim_ascii() == b"ok").then(|| "ok".to_owned())).await?;
                if remaining.next().is_some() {
                    return Ok(ControlFlow::Continue(receipt));
                }
                receipt
            }
            Self::PagerDuty { http, routing_key } => {
                let request = http.post().header(CONTENT_TYPE, "application/json").body(notification.pagerduty(routing_key));
                let receipt = |reply: &[u8]| {
                    let PagerDutyReply { status, dedup_key } = PagerDutyReply::deserialize(&mut serde_json::Deserializer::from_slice(reply)).ok()?;
                    (status == "success" && dedup_key == notification.occurrence).then_some(dedup_key)
                };
                confirmed(request, StatusCode::ACCEPTED, receipt).await?
            }
            Self::Mail(mail) => {
                let message_id = format!("<{}@{}>", notification.delivery, mail.from.email.domain());
                let message = Message::builder()
                    .from(mail.from.clone())
                    .to(mail.to.clone())
                    .message_id(Some(message_id.clone()))
                    .subject(notification.summary().to_string().replace(['\r', '\n'], " "))
                    .header(ContentType::TEXT_PLAIN)
                    .body(format!("{}\nOccurrence {}", notification.message(), notification.occurrence))?;
                format!("{} {message_id}", mail.client.send(message).await?.code())
            }
        };
        Ok(ControlFlow::Break(receipt))
    }
}

fn fingerprint<const COUNT: usize>(route: [&str; COUNT]) -> String { hex::encode(Sha256::digest(route.join("\0"))) }

// --- [HTTP]

impl Http {
    fn new(url: Url) -> Result<Self, InvalidSetting> { Ok(Self { client: http_client("alert receiver", &url, &[], identity)?, url }) }

    fn post(&self) -> RequestBuilder { self.client.post(self.url.clone()) }
}

async fn accepted(request: RequestBuilder) -> Result<Response, DeliveryError> {
    let response = request.send().await?;
    match response.status() {
        status if status.is_success() => Ok(response),
        status => {
            let retry_after = response.headers().get(RETRY_AFTER).and_then(|value| retry_delay(value.to_str().ok()?, Timestamp::now()));
            let reason = opening(response).await.ok().and_then(|reply| reason(&reply));
            Err(DeliveryError::Http { status, retry_after, reason })
        }
    }
}

async fn confirmed(request: RequestBuilder, status: StatusCode, receipt: impl FnOnce(&[u8]) -> Option<String>) -> Result<String, DeliveryError> {
    let response = accepted(request).await?;
    let (answered, reply) = (response.status(), opening(response).await?);
    receipt(&reply).filter(|_| answered == status).ok_or_else(|| DeliveryError::Http { status: answered, retry_after: None, reason: reason(&reply) })
}

async fn opening(mut response: Response) -> Result<Vec<u8>, DeliveryError> {
    const LIMIT: usize = 4 * 1024;
    let mut opening = Vec::new();
    while opening.len() < LIMIT
        && let Some(chunk) = response.chunk().await?
    {
        opening.extend(chunk.into_iter().take(LIMIT - opening.len()));
    }
    Ok(opening)
}

fn reason(reply: &[u8]) -> Option<String> { Some(String::from_utf8_lossy(reply).trim().to_owned()).filter(|reason| !reason.is_empty()) }

// --- [MESSAGES]

#[derive(Serialize)]
struct PagerDutyEvent<'notification> {
    routing_key: &'notification str,
    event_action: &'static str,
    dedup_key: &'notification str,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<PagerDutyPayload<'notification>>,
}

#[derive(Serialize)]
struct PagerDutyPayload<'notification> {
    summary: String,
    source: &'notification str,
    severity: Severity,
    timestamp: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    custom_details: Option<&'notification Notification>,
}

#[derive(Deserialize)]
struct PagerDutyReply {
    status: String,
    dedup_key: String,
}

impl Notification {
    fn message(&self) -> String { format!("{}\nSince {}\nEvaluated {}\n\n{}", self.summary(), self.since, self.through, self.evidence) }

    fn summary(&self) -> impl fmt::Display {
        fmt::from_fn(|out| {
            let transition = if self.firing { "Firing" } else { "Recovered" };
            write!(out, "{transition} {} alert {} · {}", self.severity, self.alert.rule, self.alert.definition)?;
            self.alert.subject.iter().try_for_each(|(name, value)| write!(out, " · {name}={value}"))
        })
    }

    fn pagerduty(&self, key: &SecretString) -> String {
        let event = |custom_details| {
            let payload = self.firing.then(|| PagerDutyPayload {
                summary: self.summary().to_string().chars().take(1_024).collect(),
                source: self.alert.subject.get("host.name").unwrap_or(&self.alert.definition),
                severity: self.severity,
                timestamp: self.through,
                custom_details,
            });
            let event_action = if self.firing { "trigger" } else { "resolve" };
            json!(PagerDutyEvent { routing_key: key.expose_secret(), event_action, dedup_key: &self.occurrence, payload }).to_string()
        };
        Some(event(Some(self))).filter(|encoded| encoded.len() <= 512_000).unwrap_or_else(|| event(None))
    }

    fn slack_parts(&self) -> Vec<String> {
        let suffix = format!("\nOccurrence {}", self.occurrence);
        let escaped = |character| match character {
            '&' => "&amp;".to_owned(),
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            other => other.to_string(),
        };
        let message = self.message();
        let parts = message.chars().map(escaped).coalesce(|part, next| if part.len() + next.len() + suffix.len() <= 4_000 { Ok([part, next].concat()) } else { Err((part, next)) });
        parts.map(|part| format!("{part}{suffix}")).collect()
    }
}
