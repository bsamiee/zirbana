use core::{fmt, iter, time::Duration};

use jiff::{Timestamp, fmt::rfc2822::DateTimeParser};
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Client, Response, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::InvalidSetting;
use crate::alerts::Severity;
use crate::probes::http_client;
use crate::storage::{Notification, StoreError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeliveryError {
    #[error(transparent)]
    Setting(#[from] InvalidSetting),
    #[error("send the alert request")]
    Request(#[source] reqwest::Error),
    #[error("the alert receiver returned HTTP {status}{}", reason.as_ref().map_or_default(|text| format!(" · {text}")))]
    Http { status: StatusCode, retry_after: Option<Duration>, reason: Option<String> },
    #[error("the {0} reply did not confirm acceptance")]
    Reply(&'static str),
    #[error("decode the PagerDuty reply")]
    PagerDutyReply(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error("build the alert message")]
    Message(#[from] lettre::error::Error),
    #[error("send the alert by SMTP{}", source.status().map_or_default(|status| format!(" · SMTP {status}")))]
    Smtp {
        #[source]
        source: smtp::Error,
    },
    #[error("the alert receiver did not confirm acceptance before the deadline")]
    Timeout,
    #[error("could not record delivery outcome ‘{outcome}’ · {source}")]
    Record {
        outcome: String,
        #[source]
        source: StoreError,
    },
}

impl DeliveryError {
    pub(super) const fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Http { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub(super) fn permanent(&self) -> bool {
        match self {
            Self::Http { status, .. } => status.is_client_error() && !matches!(status.as_u16(), 408 | 409 | 425 | 429),
            Self::Smtp { source } => source.is_permanent(),
            Self::Request(error) => error.is_builder(),
            Self::Setting(_) | Self::Message(_) => true,
            Self::Reply(_) | Self::PagerDutyReply(_) | Self::Timeout | Self::Record { .. } => false,
        }
    }

    pub(super) fn uncertain(&self) -> bool {
        match self {
            Self::Request(error) => !(error.is_connect() || error.is_dns() || error.is_builder()),
            Self::Http { status, .. } => status.is_server_error() || status.is_success(),
            Self::Smtp { source } => source.status().is_none(),
            Self::Reply(_) | Self::PagerDutyReply(_) | Self::Timeout | Self::Record { .. } => true,
            Self::Setting(_) | Self::Message(_) => false,
        }
    }
}

pub struct Receiver {
    transport: Transport,
    pub(super) timeout: Duration,
    pub(super) endpoint: String,
}

impl fmt::Debug for Receiver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.debug_struct("Receiver").field("timeout", &self.timeout).finish_non_exhaustive() }
}

enum Transport {
    Http { client: Client, endpoint: Url, format: Format },
    Mail(Box<Mail>),
}

enum Format {
    Webhook(HeaderMap),
    Slack,
    PagerDuty(SecretString),
}

struct Mail {
    client: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    to: Mailbox,
}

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

impl Receiver {
    pub fn webhook(endpoint: Url, headers: HeaderMap, timeout: Duration) -> Result<Self, DeliveryError> { Self::http(endpoint, Format::Webhook(headers), timeout) }

    pub fn slack(endpoint: Url, timeout: Duration) -> Result<Self, DeliveryError> { Self::http(endpoint, Format::Slack, timeout) }

    pub fn pagerduty(endpoint: Option<Url>, routing_key: SecretString, timeout: Duration) -> Result<Self, DeliveryError> {
        let endpoint = endpoint.map_or_else(|| "https://events.pagerduty.com/v2/enqueue".parse(), Ok).map_err(|error| InvalidSetting::new("PagerDuty endpoint", error.to_string()))?;
        Self::http(endpoint, Format::PagerDuty(routing_key), timeout)
    }

    pub fn mail(relay: &SecretString, from: &str, to: &str, timeout: Duration) -> Result<Self, DeliveryError> {
        let client =
            AsyncSmtpTransport::<Tokio1Executor>::from_url(relay.expose_secret()).map_err(|_| InvalidSetting::new("mail relay", "requires an SMTP connection URL"))?.timeout(Some(timeout)).build();
        let mailbox = |text: &str, field| text.parse().map_err(|_| InvalidSetting::new(field, "requires a mailbox address"));
        let mail = Mail { client, from: mailbox(from, "mail sender")?, to: mailbox(to, "mail recipient")? };
        let endpoint = hex::encode(Sha256::digest(format!("smtp\0{}\0{}", mail.from.email, mail.to.email)));
        Ok(Self { transport: Transport::Mail(Box::new(mail)), timeout, endpoint })
    }

    fn http(endpoint: Url, format: Format, timeout: Duration) -> Result<Self, DeliveryError> {
        let client = http_client("alert receiver", &endpoint, &[], |client| client.timeout(timeout))?;
        let route = match &format {
            Format::Webhook(_) => Sha256::new_with_prefix(b"webhook"),
            Format::Slack => Sha256::new_with_prefix(b"slack"),
            Format::PagerDuty(key) => Sha256::new_with_prefix(b"pagerduty\0").chain_update(key.expose_secret()),
        };
        let fingerprint = hex::encode(route.chain_update([0]).chain_update(endpoint.as_str()).finalize());
        Ok(Self { transport: Transport::Http { client, endpoint, format }, timeout, endpoint: fingerprint })
    }

    pub async fn send(&self, notification: &Notification) -> Result<String, DeliveryError> { self.resume(notification, &mut 0, async |_| Ok(())).await }

    pub(super) async fn resume(&self, notification: &Notification, completed: &mut u32, confirm: impl AsyncFn(u32) -> Result<(), StoreError>) -> Result<String, DeliveryError> {
        tokio::time::timeout(self.timeout, self.dispatch(notification, completed, confirm)).await.map_err(|_| DeliveryError::Timeout)?
    }

    async fn dispatch(&self, notification: &Notification, completed: &mut u32, confirm: impl AsyncFn(u32) -> Result<(), StoreError>) -> Result<String, DeliveryError> {
        match &self.transport {
            Transport::Http { client, endpoint, format } => {
                let post = async |request: reqwest::RequestBuilder| format.receipt(request.send().await.map_err(|error| DeliveryError::Request(error.without_url()))?, notification).await;
                match format {
                    Format::Webhook(headers) => {
                        let mut headers = headers.clone();
                        headers.insert("idempotency-key", HeaderValue::from_str(&notification.delivery).map_err(|_| InvalidSetting::new("delivery identifier", "cannot be used in a webhook header"))?);
                        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
                        post(client.post(endpoint.clone()).headers(headers).json(notification)).await
                    }
                    Format::Slack => {
                        let message = notification.message();
                        let mut parts = slack_parts(&message, &notification.occurrence).skip(*completed as usize).peekable();
                        loop {
                            let text = parts.next().ok_or(DeliveryError::Reply("Slack"))?;
                            let request = client.post(endpoint.clone()).json(&json!({ "text": text, "mrkdwn": false, "unfurl_links": false, "unfurl_media": false }));
                            let receipt = post(request).await?;
                            *completed += 1;
                            match parts.peek() {
                                None => break Ok(receipt),
                                Some(_) => confirm(*completed).await.map_err(|source| DeliveryError::Record { outcome: receipt, source })?,
                            }
                        }
                    }
                    Format::PagerDuty(routing_key) => post(client.post(endpoint.clone()).header(CONTENT_TYPE, "application/json").body(notification.pagerduty(routing_key)?)).await,
                }
            }
            Transport::Mail(mail) => {
                let message_id = format!("<{}@{}>", notification.delivery, mail.from.email.domain());
                let message = Message::builder()
                    .from(mail.from.clone())
                    .to(mail.to.clone())
                    .message_id(Some(message_id.clone()))
                    .subject(notification.summary().to_string().replace(['\r', '\n'], " "))
                    .header(ContentType::TEXT_PLAIN)
                    .body(format!("{}\nOccurrence {}", notification.message(), notification.occurrence))?;
                let response = mail.client.send(message).await.map_err(|source| DeliveryError::Smtp { source })?;
                Ok(format!("{} {message_id}", response.code()))
            }
        }
    }
}

impl Format {
    async fn receipt(&self, mut response: Response, notification: &Notification) -> Result<String, DeliveryError> {
        let status = response.status();
        match self {
            Self::Webhook(_) if status.is_success() => Ok(status.to_string()),
            Self::Slack if status == StatusCode::OK => {
                let body = reply(&mut response, false).await?;
                (body.trim_ascii() == b"ok").then(|| "ok".to_owned()).ok_or(DeliveryError::Reply("Slack"))
            }
            Self::PagerDuty(_) if status == StatusCode::ACCEPTED => {
                let body = reply(&mut response, false).await?;
                let mut json = serde_json::Deserializer::from_slice(&body);
                let reply: PagerDutyReply = serde_path_to_error::deserialize(&mut json).map_err(DeliveryError::PagerDutyReply)?;
                json.end().map_err(|_| DeliveryError::Reply("PagerDuty"))?;
                (reply.status == "success" && reply.dedup_key == notification.occurrence).then_some(reply.dedup_key).ok_or(DeliveryError::Reply("PagerDuty"))
            }
            _ => Err(DeliveryError::Http {
                status,
                retry_after: response.headers().get(RETRY_AFTER).and_then(retry_delay),
                reason: match self {
                    Self::Webhook(_) => reply(&mut response, true).await.ok().map(|body| String::from_utf8_lossy(&body).trim().to_owned()).filter(|reason| !reason.is_empty()),
                    Self::PagerDuty(_) | Self::Slack => None,
                },
            }),
        }
    }
}

impl Notification {
    fn message(&self) -> String { format!("{}\nSince {}\nEvaluated {}\n\n{}", self.summary(), self.since, self.through, self.evidence) }

    fn pagerduty(&self, key: &SecretString) -> Result<Vec<u8>, InvalidSetting> {
        let encode = |custom_details| {
            let payload = self.firing.then(|| PagerDutyPayload {
                summary: self.summary().to_string().chars().take(1_024).collect(),
                source: self.alert.subject.get("host.name").unwrap_or(&self.alert.definition),
                severity: self.severity,
                timestamp: self.through,
                custom_details,
            });
            let event_action = match payload {
                Some(_) => "trigger",
                None => "resolve",
            };
            serde_json::to_vec(&PagerDutyEvent { routing_key: key.expose_secret(), event_action, dedup_key: &self.occurrence, payload })
                .map_err(|error| InvalidSetting::new("PagerDuty event", error.to_string()))
        };
        match encode(Some(self))? {
            body if body.len() <= 512_000 => Ok(body),
            _ => encode(None),
        }
    }

    fn summary(&self) -> impl fmt::Display {
        fmt::from_fn(|out| {
            let action = if self.firing { "Firing" } else { "Recovered" };
            write!(out, "{action} {} alert {} · {}", self.severity, self.alert.rule, self.alert.definition)?;
            self.alert.subject.iter().try_for_each(|(name, value)| write!(out, " · {name}={value}"))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn slack_parts(message: &str, occurrence: &str) -> impl Iterator<Item = String> {
    let occurrence = format!("\nOccurrence {}", occurrence.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"));
    let limit = 4_000_usize.saturating_sub(occurrence.chars().count());
    let mut characters = message.chars().peekable();
    iter::from_fn(move || {
        let mut part = String::new();
        let mut remaining = limit;
        while let Some(&character) = characters.peek() {
            let mut bytes = [0; 4];
            let escaped: &str = match character {
                '&' => "&amp;",
                '<' => "&lt;",
                '>' => "&gt;",
                other => other.encode_utf8(&mut bytes),
            };
            match remaining.checked_sub(escaped.chars().count()) {
                Some(left) => remaining = left,
                None => break,
            }
            part.push_str(escaped);
            _ = characters.next();
        }
        (!part.is_empty()).then(|| {
            part.push_str(&occurrence);
            part
        })
    })
}

async fn reply(response: &mut Response, truncate: bool) -> Result<Vec<u8>, DeliveryError> {
    const LIMIT: usize = 4 * 1024;
    let mut body = Vec::new();
    while body.len() <= LIMIT
        && let Some(chunk) = response.chunk().await.map_err(|error| DeliveryError::Request(error.without_url()))?
    {
        body.extend(chunk.into_iter().take(LIMIT + 1 - body.len()));
    }
    (truncate || body.len() <= LIMIT).ok_or(DeliveryError::Reply("alert receiver"))?;
    body.truncate(LIMIT);
    Ok(body)
}

fn retry_delay(value: &HeaderValue) -> Option<Duration> {
    let value = value.to_str().ok()?.trim();
    value.parse().ok().map(Duration::from_secs).or_else(|| DateTimeParser::new().parse_timestamp(value).ok()?.duration_since(Timestamp::now()).try_into().ok())
}
