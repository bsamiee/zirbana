use core::time::Duration;

use reqwest::{Client, StatusCode, Url};
use zirbana_telemetry::storage::StoreError;

use crate::probes::{InvalidSetting, http_client};
use crate::storage::Notification;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WebhookError {
    #[error("send an alert notification")]
    Transport(#[from] reqwest::Error),
    #[error("the alert receiver returned HTTP {status}{}", reason.as_ref().map_or_default(|text| format!(": {text}")))]
    Status { status: StatusCode, reason: Option<String> },
    #[error("record that a notification arrived")]
    Store(#[from] StoreError),
}

#[derive(Debug, Clone)]
pub struct Webhook {
    client: Client,
    endpoint: Url,
}

impl Webhook {
    pub fn new(endpoint: Url, timeout: Duration) -> Result<Self, InvalidSetting> { Ok(Self { client: http_client("webhook", &endpoint, &[], |client| client.timeout(timeout))?, endpoint }) }

    pub async fn send(&self, notification: &Notification) -> Result<(), WebhookError> {
        const LIMIT: usize = 4 * 1024;
        let mut response = self.client.post(self.endpoint.clone()).header("Idempotency-Key", &notification.delivery).json(notification).send().await.map_err(reqwest::Error::without_url)?;
        let status = response.status();
        let mut body = Vec::new();
        while !status.is_success()
            && body.len() < LIMIT
            && let Ok(Some(chunk)) = response.chunk().await
        {
            body.extend_from_slice(chunk.get(..LIMIT - body.len()).unwrap_or(&chunk));
        }
        status.is_success().ok_or_else(|| WebhookError::Status { status, reason: Some(String::from_utf8_lossy(&body).trim().to_owned()).filter(|reason| !reason.is_empty()) })
    }
}
