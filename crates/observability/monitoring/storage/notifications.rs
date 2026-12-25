use core::time::Duration;
use std::collections::VecDeque;

use jiff::Timestamp;
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use zirbana_telemetry::storage::UnixNanos;

use super::{MonitoringStore, Queued, StoreError};
use crate::alerts::{Alert, AlertIdentity};
use crate::errors::InvalidSetting;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub delivery: String,
    pub alert: AlertIdentity,
    pub firing: bool,
    #[serde(deserialize_with = "jiff::fmt::serde::timestamp::nanosecond::required::deserialize")]
    pub since: Timestamp,
    #[serde(deserialize_with = "jiff::fmt::serde::timestamp::nanosecond::required::deserialize")]
    pub through: Timestamp,
    pub evidence: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct Webhook {
    client: Client,
    endpoint: Url,
}

#[derive(Debug, Default)]
pub struct Deliveries {
    pub accepted: u64,
    pub failures: Vec<(AlertIdentity, WebhookError)>,
}

#[derive(Debug, thiserror::Error)]
pub enum WebhookError {
    #[error("send an alert notification")]
    Transport(#[from] reqwest::Error),
    #[error("the alert receiver returned HTTP {0}")]
    Status(StatusCode),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn record_alerts<E: Serialize>(&self, definition: &str, rules: &[&str], alerts: impl IntoIterator<Item = Alert<E>>, destinations: &[&str], through: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        sqlx::query(
            "
            INSERT INTO monitoring_alert (identity, definition, firing, since, through, evidence)
            SELECT value -> 'identity', ?4, value ->> 'firing', ?2, ?2, value -> 'evidence' FROM json_each(?1) WHERE value ->> 'firing' IS NOT NULL
            ON CONFLICT (identity) DO UPDATE SET
                definition = excluded.definition, firing = excluded.firing, since = iif(firing = excluded.firing, since, excluded.since), through = excluded.through, evidence = excluded.evidence
            WHERE excluded.through > through;

            UPDATE monitoring_alert SET firing = FALSE, since = ?2, through = ?2
            WHERE firing AND definition = ?4 AND through <= ?2 AND identity ->> 'rule' NOT IN (SELECT value FROM json_each(?5));

            INSERT INTO delivery (topic, destination, item)
            SELECT 'alerts', receiver.destination, json_object(
                'delivery', lower(hex(randomblob(16))), 'alert', json(identity), 'firing', json(iif(firing, 'true', 'false')), 'since', since, 'through', through, 'evidence', json(evidence)
            )
            FROM (
                SELECT entry.value -> 'identity' AS alert, destination.value AS destination FROM json_each(?1) AS entry CROSS JOIN json_each(?3) AS destination
                UNION
                SELECT item -> 'alert', destination FROM delivery WHERE topic = 'alerts'
            ) AS receiver JOIN monitoring_alert ON identity = receiver.alert
            WHERE firing <> ifnull((
                SELECT item ->> 'firing' FROM delivery WHERE (topic, destination, item -> 'alert') = ('alerts', receiver.destination, identity) ORDER BY sequence DESC LIMIT 1
            ), FALSE);

            DELETE FROM monitoring_alert
            WHERE NOT firing AND definition = ?4 AND identity ->> 'rule' NOT IN (SELECT value FROM json_each(?5)) AND identity NOT IN (SELECT item -> 'alert' FROM delivery WHERE topic = 'alerts');
            ",
        )
        .bind(Json(alerts.into_iter().collect::<Vec<_>>()))
        .bind(UnixNanos::from(through))
        .bind(Json(destinations))
        .bind(definition)
        .bind(Json(rules))
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn pending(&self, destination: Option<&str>) -> Result<Vec<Queued<Notification>>, StoreError> { self.database.pending("alerts", destination).await }

    pub async fn acknowledge(&self, notification: &Queued<Notification>) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        sqlx::query(
            "
            UPDATE delivery SET settled = TRUE WHERE sequence = ?1;
            DELETE FROM delivery WHERE (topic, destination, item -> 'alert') = (SELECT topic, destination, item -> 'alert' FROM delivery WHERE sequence = ?1)
                AND (sequence < ?1 OR sequence = ?1 AND NOT item ->> 'firing');
            ",
        )
        .bind(notification.sequence)
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn deliver(&self, destination: &str, webhook: &Webhook) -> Result<Deliveries, StoreError> {
        let mut deliveries = Deliveries::default();
        let mut owed = VecDeque::from(self.pending(Some(destination)).await?);
        while let Some(notification) = owed.pop_front() {
            match webhook.send(&notification.item).await {
                Ok(()) => {
                    self.acknowledge(&notification).await?;
                    deliveries.accepted += 1;
                }
                Err(error) => {
                    owed.retain(|later| matches!(error, WebhookError::Status(_)) && later.item.alert != notification.item.alert);
                    deliveries.failures.push((notification.item.alert, error));
                }
            }
        }
        Ok(deliveries)
    }
}

impl Webhook {
    pub fn new(endpoint: Url, timeout: Duration) -> Result<Self, InvalidSetting> {
        matches!(endpoint.scheme(), "http" | "https").ok_or_else(|| InvalidSetting::new("webhook", "is no HTTP or HTTPS address"))?;
        let client = Client::builder().redirect(Policy::none()).timeout(timeout).build();
        Ok(Self { client: client.map_err(|source| InvalidSetting::new("webhook", source.to_string()))?, endpoint })
    }

    pub async fn send(&self, notification: &Notification) -> Result<(), WebhookError> {
        let request = self.client.post(self.endpoint.clone()).header("Idempotency-Key", &notification.delivery).json(notification);
        let status = request.send().await.map_err(reqwest::Error::without_url)?.status();
        status.is_success().ok_or(WebhookError::Status(status))
    }
}
