use jiff::Timestamp;
use opentelemetry_semantic_conventions::attribute::HOST_NAME;
use reqwest::StatusCode;
use reqwest::header::CONTENT_TYPE;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::{DeliveryError, Http, Notice, Notification, confirmed};
use crate::alerts::Severity;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct PagerDuty {
    pub(super) http: Http,
    pub(super) routing_key: SecretString,
}

#[derive(Serialize)]
struct Request<'notification> {
    routing_key: &'notification str,
    dedup_key: Uuid,
    #[serde(flatten)]
    event: Event<'notification>,
}

#[derive(Serialize)]
#[serde(tag = "event_action", rename_all = "lowercase")]
enum Event<'notification> {
    Trigger { payload: Payload<'notification> },
    Resolve,
}

#[derive(Serialize)]
struct Payload<'notification> {
    summary: String,
    source: &'notification str,
    severity: Severity,
    timestamp: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    custom_details: Option<&'notification Notification>,
}

#[derive(Deserialize)]
struct Reply {
    status: String,
    dedup_key: Uuid,
}

impl PagerDuty {
    pub(super) async fn send(&self, notification: &Notification) -> Result<String, DeliveryError> {
        let request = self.http.post().header(CONTENT_TYPE, "application/json").body(self.event(notification));
        let receipt = |status: StatusCode, reply: &str| {
            let Reply { status: event, dedup_key } = Reply::deserialize(&mut serde_json::Deserializer::from_str(reply)).ok()?;
            (status == StatusCode::ACCEPTED && event == "success" && dedup_key == notification.occurrence).then(|| dedup_key.to_string())
        };
        confirmed(request, receipt).await
    }

    fn event(&self, notification: &Notification) -> String {
        const SUMMARY_LIMIT: usize = 1_024;
        const EVENT_LIMIT: usize = 512_000;
        let Notification { occurrence, alert, firing, through, notice: Notice { severity, .. }, .. } = notification;
        let event = |custom_details| {
            let payload = || Payload {
                summary: notification.summary().to_string().chars().take(SUMMARY_LIMIT).collect(),
                source: alert.subject.get(HOST_NAME).unwrap_or(&alert.definition),
                severity: *severity,
                timestamp: *through,
                custom_details,
            };
            let event = if *firing { Event::Trigger { payload: payload() } } else { Event::Resolve };
            json!(Request { routing_key: self.routing_key.expose_secret(), dedup_key: *occurrence, event }).to_string()
        };
        Some(event(Some(notification))).filter(|encoded| encoded.len() <= EVENT_LIMIT).unwrap_or_else(|| event(None))
    }
}
