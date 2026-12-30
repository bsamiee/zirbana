use core::{convert::identity, fmt, time::Duration};
use std::io::ErrorKind;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::time::{error::Elapsed, timeout};
use uuid::Uuid;
use zirbana_telemetry::signals::retry_delay;
use zirbana_telemetry::storage::StoreError;

use self::pagerduty::PagerDuty;
use super::{AlertIdentity, Severity};
use crate::InvalidSetting;
use crate::probes::connections::http_client;

// --- [MODULES] -------------------------------------------------------------------------

mod pagerduty;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Route {
    pub receiver: String,
    pub endpoint_id: String,
}

impl Route {
    fn new<const COUNT: usize>(receiver: &str, endpoint: [&str; COUNT]) -> Self { Self { receiver: receiver.to_owned(), endpoint_id: hex::encode(Sha256::digest(endpoint.join("\0"))) } }
}

#[derive(derive_more::Debug)]
pub struct Receiver {
    pub(super) route: Route,
    pub(super) minimum: Severity,
    #[debug(skip)]
    transport: Transport,
    pub(super) timeout: Duration,
}

enum Transport {
    Webhook { http: Http, headers: HeaderMap },
    Slack(Http),
    PagerDuty(PagerDuty),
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

// --- [NOTIFICATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Notice {
    pub severity: Severity,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub through: Timestamp,
    pub evidence: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub delivery: Uuid,
    pub occurrence: Uuid,
    pub alert: AlertIdentity,
    pub firing: bool,
    pub since: Timestamp,
    #[serde(flatten)]
    pub notice: Notice,
}

pub(super) struct Receipt {
    pub(super) text: String,
    pub(super) is_last: bool,
}

impl From<String> for Receipt {
    fn from(text: String) -> Self { Self { text, is_last: true } }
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
    #[error("another sender took over before the outcome ‘{}’ was recorded", outcome.as_ref().map_or_else(Either::Left, Either::Right))]
    Displaced { outcome: Result<String, Box<Self>> },
}

impl From<reqwest::Error> for DeliveryError {
    fn from(source: reqwest::Error) -> Self { Self::Request(source.without_url()) }
}

impl DeliveryError {
    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        match self {
            Self::Message(_) => ErrorKind::InvalidInput,
            Self::Request(source) if source.is_builder() => ErrorKind::InvalidInput,
            Self::Request(source) if source.is_timeout() => ErrorKind::TimedOut,
            Self::Http { status, .. } => match *status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => ErrorKind::PermissionDenied,
                StatusCode::REQUEST_TIMEOUT => ErrorKind::TimedOut,
                StatusCode::CONFLICT | StatusCode::TOO_EARLY | StatusCode::TOO_MANY_REQUESTS => ErrorKind::ResourceBusy,
                status if status.is_client_error() => ErrorKind::InvalidInput,
                _ => ErrorKind::Other,
            },
            Self::Smtp(source) if source.is_permanent() => ErrorKind::InvalidInput,
            Self::Timeout(_) => ErrorKind::TimedOut,
            Self::Record { source, .. } => source.kind(),
            Self::Displaced { .. } => ErrorKind::Interrupted,
            Self::Request(_) | Self::Smtp(_) => ErrorKind::Other,
        }
    }

    #[must_use]
    pub fn is_refusal(&self) -> bool { !matches!(self, Self::Record { .. }) && matches!(self.kind(), ErrorKind::InvalidInput | ErrorKind::PermissionDenied) }

    pub(super) fn leaves_doubt(&self) -> bool {
        match self {
            Self::Message(_) => false,
            Self::Request(source) => !(source.is_builder() || source.is_connect() || source.is_dns()),
            Self::Http { status, .. } => status.is_server_error() || status.is_success(),
            Self::Smtp(source) => source.status().is_none(),
            Self::Timeout(_) | Self::Record { .. } | Self::Displaced { .. } => true,
        }
    }

    pub(super) const fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Http { retry_after, .. } => *retry_after,
            Self::Request(_) | Self::Message(_) | Self::Smtp(_) | Self::Timeout(_) | Self::Record { .. } | Self::Displaced { .. } => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECEIVERS]

impl Receiver {
    pub fn webhook(name: &str, endpoint: Url, headers: HeaderMap, timeout: Duration) -> Result<Self, InvalidSetting> {
        let http = Http::new(endpoint)?;
        Ok(Self { route: Route::new(name, ["webhook", http.url.as_str()]), minimum: Severity::Info, transport: Transport::Webhook { http, headers }, timeout })
    }

    pub fn slack(name: &str, endpoint: Url, timeout: Duration) -> Result<Self, InvalidSetting> {
        let http = Http::new(endpoint)?;
        Ok(Self { route: Route::new(name, ["slack", http.url.as_str()]), minimum: Severity::Info, transport: Transport::Slack(http), timeout })
    }

    pub fn pagerduty(name: &str, endpoint: Option<Url>, routing_key: SecretString, timeout: Duration) -> Result<Self, InvalidSetting> {
        let endpoint = endpoint.map_or_else(|| "https://events.pagerduty.com/v2/enqueue".parse(), Ok).map_err(|error| InvalidSetting::new("PagerDuty endpoint", error.to_string()))?;
        let http = Http::new(endpoint)?;
        let route = Route::new(name, ["pagerduty", routing_key.expose_secret(), http.url.as_str()]);
        Ok(Self { route, minimum: Severity::Info, transport: Transport::PagerDuty(PagerDuty { http, routing_key }), timeout })
    }

    pub fn mail(name: &str, relay: &SecretString, from: &str, to: &str, timeout: Duration) -> Result<Self, InvalidSetting> {
        let relay = AsyncSmtpTransport::<Tokio1Executor>::from_url(relay.expose_secret()).map_err(|_| InvalidSetting::new("mail relay", "requires an SMTP connection URL"))?;
        let mailbox = |text: &str, setting| text.parse::<Mailbox>().map_err(|_| InvalidSetting::new(setting, "requires a mailbox address"));
        let mail = Mail { client: relay.timeout(Some(timeout)).build(), from: mailbox(from, "mail sender")?, to: mailbox(to, "mail recipient")? };
        let route = Route::new(name, ["smtp", mail.from.email.as_ref(), mail.to.email.as_ref()]);
        Ok(Self { route, minimum: Severity::Info, transport: Transport::Mail(Box::new(mail)), timeout })
    }

    #[must_use]
    pub fn with_minimum(self, minimum: Severity) -> Self { Self { minimum, ..self } }

    #[must_use]
    pub fn name(&self) -> &str { &self.route.receiver }

    pub(super) const fn deduplicates(&self) -> bool {
        match self.transport {
            Transport::Webhook { .. } | Transport::PagerDuty(_) | Transport::Mail(_) => true,
            Transport::Slack(_) => false,
        }
    }

    pub(super) async fn send(&self, notification: &Notification, completed_parts: u32) -> Result<Receipt, DeliveryError> {
        let sending = async {
            match &self.transport {
                Transport::Webhook { http, headers } => {
                    let request = http.post().header("idempotency-key", notification.delivery.to_string()).headers(headers.clone()).json(notification);
                    accepted(request).await.map(|response| response.status().to_string().into())
                }
                Transport::Slack(http) => http.post_part(notification, completed_parts).await,
                Transport::PagerDuty(pagerduty) => pagerduty.send(notification).await.map(Receipt::from),
                Transport::Mail(mail) => mail.send(notification).await.map(Receipt::from),
            }
        };
        timeout(self.timeout, sending).await?
    }
}

impl Mail {
    async fn send(&self, notification: &Notification) -> Result<String, DeliveryError> {
        let message_id = format!("<{}@{}>", notification.delivery, self.from.email.domain());
        let message = Message::builder()
            .from(self.from.clone())
            .to(self.to.clone())
            .message_id(Some(message_id.clone()))
            .subject(notification.summary().to_string().replace(['\r', '\n'], " "))
            .header(ContentType::TEXT_PLAIN)
            .body(format!("{}\nOccurrence {}", notification.message(), notification.occurrence))?;
        Ok(format!("{} {message_id}", self.client.send(message).await?.code()))
    }
}

// --- [REQUESTS]

impl Http {
    fn new(url: Url) -> Result<Self, InvalidSetting> { Ok(Self { client: http_client("alert receiver", &url, &[], &[], identity)?, url }) }

    fn post(&self) -> RequestBuilder { self.client.post(self.url.clone()) }

    async fn post_part(&self, notification: &Notification, completed_parts: u32) -> Result<Receipt, DeliveryError> {
        #[derive(Serialize)]
        struct Post<'part> {
            text: Option<&'part str>,
            mrkdwn: bool = false,
            unfurl_links: bool = false,
            unfurl_media: bool = false,
        }

        let parts = notification.parts();
        let mut remaining = parts.iter().skip(completed_parts as usize);
        let request = self.post().json(&Post { text: remaining.next().map(String::as_str), .. });
        let text = confirmed(request, StatusCode::OK, |reply| (reply.trim_ascii() == b"ok").then(|| "ok".to_owned())).await?;
        Ok(Receipt { text, is_last: remaining.next().is_none() })
    }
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

impl Notification {
    fn summary(&self) -> impl fmt::Display { fmt::from_fn(|out| write!(out, "{} {} alert {}", if self.firing { "Firing" } else { "Recovered" }, self.notice.severity, self.alert)) }

    fn message(&self) -> String { format!("{}\nSince {}\nEvaluated {}\n\n{}", self.summary(), self.since, self.notice.through, self.notice.evidence) }

    fn parts(&self) -> Vec<String> {
        const LIMIT: usize = 4_000;
        let suffix = format!("\nOccurrence {}", self.occurrence);
        let escaped = |character| match character {
            '&' => "&amp;".to_owned(),
            '<' => "&lt;".to_owned(),
            '>' => "&gt;".to_owned(),
            other => other.to_string(),
        };
        let message = self.message();
        let parts = message.chars().map(escaped).coalesce(|mut part, next| {
            if part.len() + next.len() + suffix.len() > LIMIT {
                return Err((part, next));
            }
            part.push_str(&next);
            Ok(part)
        });
        parts.map(|part| format!("{part}{suffix}")).collect()
    }
}
