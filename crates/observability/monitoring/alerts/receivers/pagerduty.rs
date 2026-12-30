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
    event_action: Action,
    dedup_key: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<Payload<'notification>>,
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Trigger,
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
    dedup_key: String,
}

impl PagerDuty {
    pub(super) async fn send(&self, notification: &Notification) -> Result<String, DeliveryError> {
        let request = self.http.post().header(CONTENT_TYPE, "application/json").body(self.event(notification));
        let receipt = |reply: &[u8]| {
            let Reply { status, dedup_key } = Reply::deserialize(&mut serde_json::Deserializer::from_slice(reply)).ok()?;
            (status == "success" && dedup_key == notification.occurrence.to_string()).then_some(dedup_key)
        };
        confirmed(request, StatusCode::ACCEPTED, receipt).await
    }

    fn event(&self, notification: &Notification) -> String {
        const SUMMARY_LIMIT: usize = 1_024;
        const EVENT_LIMIT: usize = 512_000;
        let Notification { occurrence, alert, firing, notice: Notice { severity, through, .. }, .. } = notification;
        let event = |custom_details| {
            let payload = firing.then(|| Payload {
                summary: notification.summary().to_string().chars().take(SUMMARY_LIMIT).collect(),
                source: alert.subject.get(HOST_NAME).unwrap_or(&alert.definition),
                severity: *severity,
                timestamp: *through,
                custom_details,
            });
            let event_action = if *firing { Action::Trigger } else { Action::Resolve };
            json!(Request { routing_key: self.routing_key.expose_secret(), event_action, dedup_key: *occurrence, payload }).to_string()
        };
        Some(event(Some(notification))).filter(|encoded| encoded.len() <= EVENT_LIMIT).unwrap_or_else(|| event(None))
    }
}
