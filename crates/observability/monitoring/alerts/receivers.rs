use core::{convert::identity, fmt, time::Duration};
use std::io::ErrorKind;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use opentelemetry_semantic_conventions::attribute::HOST_NAME;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{error::Elapsed, timeout};
use uuid::Uuid;
use zirbana_telemetry::signals::retry_delay;
use zirbana_telemetry::storage::StoreError;

use super::occurrences::identifier;
use super::{AlertIdentity, Severity};
use crate::InvalidSetting;
use crate::probes::connections::http_client;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, derive_more::Debug)]
pub struct Receiver {
    pub(super) id: Uuid,
    pub(super) name: String,
    pub(super) minimum: Severity,
    pub(super) delay: Duration,
    pub(super) pause: Duration,
    pub(super) timeout: Duration,
    #[debug(skip)]
    transport: Transport,
}

impl Receiver {
    pub fn webhook(name: &str, endpoint: Url, headers: HeaderMap, timeout: Duration) -> Result<Self, InvalidSetting> {
        let http = Http::new(endpoint)?;
        Ok(Self::new(identifier(&(name, "webhook", http.url.as_str())), name, Transport::Webhook { http, headers }, timeout))
    }

    pub fn slack(name: &str, endpoint: Url, timeout: Duration) -> Result<Self, InvalidSetting> {
        let http = Http::new(endpoint)?;
        Ok(Self { pause: Duration::from_secs(1), ..Self::new(identifier(&(name, "slack", http.url.as_str())), name, Transport::Slack(http), timeout) })
    }

    pub fn pagerduty(name: &str, endpoint: Option<Url>, routing_key: SecretString, timeout: Duration) -> Result<Self, InvalidSetting> {
        let endpoint = endpoint.map_or_else(|| "https://events.pagerduty.com/v2/enqueue".parse(), Ok).map_err(|error| InvalidSetting::new("PagerDuty endpoint", error.to_string()))?;
        let http = Http::new(endpoint)?;
        let id = identifier(&(name, "pagerduty", routing_key.expose_secret(), http.url.as_str()));
        Ok(Self::new(id, name, Transport::PagerDuty { http, routing_key }, timeout))
    }

    pub fn mail(name: &str, relay: &SecretString, from: &str, to: &str, timeout: Duration) -> Result<Self, InvalidSetting> {
        let relay = AsyncSmtpTransport::<Tokio1Executor>::from_url(relay.expose_secret()).map_err(|_| InvalidSetting::new("mail relay", "requires an SMTP connection URL"))?;
        let mailbox = |text: &str, setting| text.parse::<Mailbox>().map_err(|_| InvalidSetting::new(setting, "requires a mailbox address"));
        let (from, to) = (mailbox(from, "mail sender")?, mailbox(to, "mail recipient")?);
        let id = identifier(&(name, "smtp", from.email.to_string(), to.email.to_string()));
        Ok(Self::new(id, name, Transport::Mail { client: relay.timeout(Some(timeout)).build(), from, to }, timeout))
    }

    pub fn with_minimum(self, minimum: Severity) -> Self { Self { minimum, ..self } }
    pub fn with_delay(self, delay: Duration) -> Self { Self { delay, ..self } }

    pub fn name(&self) -> &str { &self.name }

    pub(super) const fn deduplicates(&self) -> bool { !matches!(self.transport, Transport::Slack(_)) }

    pub(super) async fn send(&self, notification: &Notification) -> Result<String, DeliveryError> {
        let sending = async {
            match &self.transport {
                Transport::Webhook { http, headers } => {
                    let request = http.post().header("idempotency-key", notification.delivery.to_string()).headers(headers.clone()).json(notification);
                    accepted(request).await.map(|response| response.status().to_string())
                }
                Transport::Slack(http) => {
                    let is_posted = |status: StatusCode, reply: &str| (status == StatusCode::OK && reply == "ok").then(|| reply.to_owned());
                    confirmed(http.post().json(&notification.slack_message()), is_posted).await
                }
                Transport::PagerDuty { http, routing_key } => {
                    let incident = notification.occurrence.to_string();
                    let is_enqueued = |status: StatusCode, reply: &str| {
                        let reply = reply.parse::<Value>().ok()?;
                        (status == StatusCode::ACCEPTED && reply.get("status")? == "success" && reply.get("dedup_key")? == incident.as_str()).then_some(incident)
                    };
                    confirmed(http.post().json(&notification.pagerduty_event(routing_key)), is_enqueued).await
                }
                Transport::Mail { client, from, to } => {
                    let id = format!("<{}@{}>", notification.delivery, from.email.domain());
                    let reply = client.send(notification.mail(from.clone(), to.clone(), id.clone())?).await?;
                    Ok(format!("{} {id}", reply.code()))
                }
            }
        };
        timeout(self.timeout, sending).await?
    }

    fn new(id: Uuid, name: &str, transport: Transport, timeout: Duration) -> Self {
        Self { id, name: name.to_owned(), minimum: Severity::Info, delay: Duration::ZERO, pause: Duration::ZERO, timeout, transport }
    }
}

#[derive(Clone)]
enum Transport {
    Webhook { http: Http, headers: HeaderMap },
    Slack(Http),
    PagerDuty { http: Http, routing_key: SecretString },
    Mail { client: AsyncSmtpTransport<Tokio1Executor>, from: Mailbox, to: Mailbox },
}

#[derive(Clone)]
struct Http {
    client: Client,
    url: Url,
}

impl Http {
    fn new(url: Url) -> Result<Self, InvalidSetting> { Ok(Self { client: http_client("alert receiver", &url, &[], &[], identity)?, url }) }
    fn post(&self) -> RequestBuilder { self.client.post(self.url.clone()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub delivery: Uuid,
    pub occurrence: Uuid,
    pub alert: AlertIdentity,
    pub firing: bool,
    pub since: Timestamp,
    pub through: Timestamp,
    pub severity: Severity,
    pub evidence: Value,
}

impl Notification {
    fn summary(&self) -> impl fmt::Display { fmt::from_fn(|out| write!(out, "{} {} alert {}", if self.firing { "Firing" } else { "Recovered" }, self.severity, self.alert)) }

    fn message(&self, limit: usize) -> String {
        const NOTE: usize = 100;
        let whole = format!("{}\nSince {}\nEvaluated {}\nOccurrence {}\n\n{}", self.summary(), self.since, self.through, self.occurrence, self.evidence);
        let ends = |characters| whole.char_indices().nth(characters).map(|(end, _)| end);
        let excerpt = ends(limit).and_then(|_| whole.split_at_checked(ends(limit.saturating_sub(NOTE))?));
        let excerpt = excerpt.map(|(shown, left)| format!("{shown}…\n\nThe monitor has {} more characters of this alert.", left.chars().count()));
        excerpt.unwrap_or(whole)
    }

    fn mail(&self, from: Mailbox, to: Mailbox, id: String) -> Result<Message, lettre::error::Error> {
        let subject = self.summary().to_string().replace(['\r', '\n'], " ");
        Message::builder().from(from).to(to).message_id(Some(id)).subject(subject).header(ContentType::TEXT_PLAIN).body(self.message(usize::MAX))
    }

    fn slack_message(&self) -> Value {
        const SECTION_LIMIT: usize = 3_000;
        const MESSAGE_LIMIT: usize = 50;
        let summary = self.summary().to_string().chars().take(SECTION_LIMIT).collect::<String>();
        let sections = self.message(MESSAGE_LIMIT * SECTION_LIMIT).chars().chunks(SECTION_LIMIT).into_iter().map(String::from_iter).collect::<Vec<_>>();
        json!({
            "text": summary.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"),
            "blocks": sections.iter().map(|text| json!({ "type": "section", "text": { "type": "plain_text", "text": text, "emoji": false } })).collect::<Vec<_>>(),
        })
    }

    fn pagerduty_event(&self, routing_key: &SecretString) -> Value {
        const SUMMARY_LIMIT: usize = 1_024;
        const EVENT_LIMIT: usize = 512_000;
        let Self { occurrence, alert, firing, through, severity, .. } = self;
        let routing_key = routing_key.expose_secret();
        if !firing {
            return json!({ "routing_key": routing_key, "dedup_key": occurrence, "event_action": "resolve" });
        }
        let trigger = |details: Value| {
            let summary = self.summary().to_string().chars().take(SUMMARY_LIMIT).collect::<String>();
            let source = alert.subject.get(HOST_NAME).unwrap_or(&alert.definition);
            let payload = json!({ "summary": summary, "source": source, "severity": severity, "timestamp": through, "custom_details": details });
            json!({ "routing_key": routing_key, "dedup_key": occurrence, "event_action": "trigger", "payload": payload })
        };
        Some(trigger(json!(self))).filter(|event| event.to_string().len() <= EVENT_LIMIT).unwrap_or_else(|| trigger(json!({ "excerpt": self.message(EVENT_LIMIT / 8) })))
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeliveryError {
    #[error("send the alert request")]
    Request(#[source] reqwest::Error),
    #[error("the alert receiver returned HTTP {status}{}{reason}", if reason.is_empty() { "" } else { " · " })]
    Http { status: StatusCode, retry_after: Option<Duration>, reason: String },
    #[error("build the alert message")]
    Message(#[from] lettre::error::Error),
    #[error("send the alert by SMTP{}", .0.status().map_or_default(|status| format!(" · SMTP {status}")))]
    Smtp(#[from] smtp::Error),
    #[error("the alert receiver did not confirm acceptance before the deadline")]
    Timeout(#[from] Elapsed),
    #[error("the outcome ‘{}’ was not recorded, as {source}", outcome.as_ref().map_or_else(Either::Left, Either::Right))]
    Unrecorded { outcome: Result<String, Box<Self>>, source: StoreError },
}

impl DeliveryError {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Message(_) => ErrorKind::InvalidInput,
            Self::Request(source) if source.is_builder() => ErrorKind::InvalidInput,
            Self::Request(source) if source.is_connect() || source.is_dns() => ErrorKind::NotConnected,
            Self::Request(source) if source.is_timeout() => ErrorKind::TimedOut,
            Self::Http { status, .. } => match *status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ErrorKind::PermissionDenied,
                StatusCode::REQUEST_TIMEOUT | StatusCode::CONFLICT | StatusCode::TOO_EARLY | StatusCode::TOO_MANY_REQUESTS => ErrorKind::ResourceBusy,
                status if status.is_redirection() || status.is_client_error() => ErrorKind::InvalidInput,
                _ => ErrorKind::Other,
            },
            Self::Smtp(source) if source.is_permanent() => ErrorKind::InvalidInput,
            Self::Smtp(source) if source.is_transient() => ErrorKind::ResourceBusy,
            Self::Timeout(_) => ErrorKind::TimedOut,
            Self::Unrecorded { source, .. } => source.kind(),
            Self::Request(_) | Self::Smtp(_) => ErrorKind::Other,
        }
    }

    pub fn is_refusal(&self) -> bool { !matches!(self, Self::Unrecorded { .. }) && matches!(self.kind(), ErrorKind::InvalidInput | ErrorKind::PermissionDenied) }

    pub(super) fn leaves_doubt(&self) -> bool { matches!(self.kind(), ErrorKind::TimedOut | ErrorKind::Other) }
    pub(super) const fn retry_after(&self) -> Option<Duration> { if let Self::Http { retry_after, .. } = self { *retry_after } else { None } }
}

impl From<reqwest::Error> for DeliveryError {
    fn from(source: reqwest::Error) -> Self { Self::Request(source.without_url()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn accepted(request: RequestBuilder) -> Result<Response, DeliveryError> {
    let response = request.send().await?;
    match response.status() {
        status if status.is_success() => Ok(response),
        status => {
            let retry_after = response.headers().get(RETRY_AFTER).and_then(|value| retry_delay(value.to_str().ok()?, Timestamp::now()));
            Err(DeliveryError::Http { status, retry_after, reason: opening(response).await.unwrap_or_default() })
        }
    }
}

async fn confirmed(request: RequestBuilder, receipt: impl FnOnce(StatusCode, &str) -> Option<String>) -> Result<String, DeliveryError> {
    let response = accepted(request).await?;
    let (status, reply) = (response.status(), opening(response).await?);
    receipt(status, &reply).ok_or(DeliveryError::Http { status, retry_after: None, reason: reply })
}

async fn opening(mut response: Response) -> Result<String, DeliveryError> {
    const LIMIT: usize = 4 * 1024;
    let mut opening = Vec::new();
    while opening.len() < LIMIT
        && let Some(chunk) = response.chunk().await?
    {
        opening.extend(chunk.into_iter().take(LIMIT - opening.len()));
    }
    Ok(String::from_utf8_lossy(&opening).trim().to_owned())
}
