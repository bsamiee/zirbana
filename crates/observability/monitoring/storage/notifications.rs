use core::time::Duration;

use jiff::Timestamp;
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode, Url};
use serde::Serialize;
use sqlx::types::Json;
use zirbana_telemetry::storage::UnixNanos;

use super::{MonitoringStore, StoreError};
use crate::alerts::{Alert, AlertIdentity};
use crate::errors::InvalidSetting;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct Notification {
    #[serde(skip)]
    pub sequence: i64,
    #[serde(skip)]
    pub destination: String,
    pub delivery: String,
    #[sqlx(json)]
    pub alert: AlertIdentity,
    pub firing: bool,
    #[sqlx(try_from = "UnixNanos")]
    pub since: Timestamp,
    #[sqlx(try_from = "UnixNanos")]
    pub through: Timestamp,
    #[sqlx(json)]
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
    pub async fn record_alerts<E: Serialize>(&self, alerts: impl IntoIterator<Item = Alert<E>>, destinations: &[&str], through: Timestamp) -> Result<(), StoreError> {
        const UNATTENDED: Duration = Duration::from_hours(48);
        let mut transaction = self.database.writer()?.begin().await?;
        sqlx::query(
            "
            UPDATE monitoring_alert SET through = ?2
            WHERE through < ?2 AND identity IN (SELECT value -> 'identity' FROM json_each(?1) WHERE value ->> 'firing' IS NULL);

            INSERT INTO monitoring_alert (identity, firing, since, through, evidence)
            SELECT value -> 'identity', value ->> 'firing', ?2, ?2, value -> 'evidence' FROM json_each(?1) WHERE value ->> 'firing' IS NOT NULL
            ON CONFLICT (identity) DO UPDATE SET
                firing = excluded.firing, since = iif(firing = excluded.firing, since, excluded.since), through = excluded.through, evidence = excluded.evidence
            WHERE excluded.through > through;

            UPDATE monitoring_alert SET firing = FALSE, since = ?2 WHERE firing AND through < ?2 - ?4;

            INSERT INTO monitoring_notification (alert, destination, firing, since, through, evidence)
            SELECT alert.identity, receiver.destination, alert.firing, alert.since, alert.through, alert.evidence
            FROM (
                SELECT entry.value -> 'identity' AS alert, destination.value AS destination FROM json_each(?1) AS entry CROSS JOIN json_each(?3) AS destination
                UNION
                SELECT alert, destination FROM monitoring_notification
            ) AS receiver JOIN monitoring_alert AS alert ON alert.identity = receiver.alert
            WHERE alert.firing <> ifnull((
                SELECT told.firing FROM monitoring_notification AS told WHERE (told.alert, told.destination) = (receiver.alert, receiver.destination) ORDER BY told.sequence DESC LIMIT 1
            ), FALSE);

            DELETE FROM monitoring_alert WHERE NOT firing AND through < ?2 - ?4 AND identity NOT IN (SELECT alert FROM monitoring_notification);
            ",
        )
        .bind(Json(alerts.into_iter().collect::<Vec<_>>()))
        .bind(UnixNanos::from(through))
        .bind(Json(destinations))
        .bind(i64::try_from(UNATTENDED.as_nanos()).unwrap_or(i64::MAX))
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn pending(&self, destination: Option<&str>) -> Result<Vec<Notification>, StoreError> {
        let Some(readers) = self.database.readers() else { return Ok(Vec::new()) };
        let pending = sqlx::query_as(
            "
            SELECT sequence, destination, delivery, alert, firing, since, through, evidence
            FROM monitoring_notification WHERE NOT acknowledged AND destination = ifnull(?, destination) ORDER BY sequence
            ",
        );
        Ok(pending.bind(destination).fetch_all(readers).await?)
    }

    pub async fn acknowledge(&self, notification: &Notification) -> Result<(), StoreError> {
        let mut transaction = self.database.writer()?.begin().await?;
        sqlx::query(
            "
            UPDATE monitoring_notification SET acknowledged = TRUE WHERE sequence = ?1;
            DELETE FROM monitoring_notification AS told WHERE told.acknowledged AND EXISTS (
                SELECT 1 FROM monitoring_notification AS later
                WHERE (later.alert, later.destination) = (told.alert, told.destination) AND later.sequence >= told.sequence AND later.acknowledged AND NOT later.firing
            );
            ",
        )
        .bind(notification.sequence)
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn deliver(&self, destination: &str, webhook: &Webhook) -> Result<Deliveries, StoreError> {
        let mut deliveries = Deliveries::default();
        for notification in self.pending(Some(destination)).await? {
            if deliveries.failures.iter().any(|(alert, _)| *alert == notification.alert) {
                continue;
            }
            match webhook.send(&notification).await {
                Ok(()) => {
                    self.acknowledge(&notification).await?;
                    deliveries.accepted += 1;
                }
                Err(error @ WebhookError::Status(_)) => deliveries.failures.push((notification.alert, error)),
                Err(error @ WebhookError::Transport(_)) => {
                    deliveries.failures.push((notification.alert, error));
                    break;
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
