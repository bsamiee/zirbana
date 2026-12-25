use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use sqlx::Transaction;
use sqlx::types::Json;
use sqlx_sqlite::Sqlite;
use zirbana_telemetry::storage::{Sample, StoredSeries, UnixNanos};

use super::{MonitoringStore, Queued, StoreError};
use crate::alerts::{Alert, AlertIdentity, Bound, ThresholdRule, ThresholdState};
use crate::errors::InvalidSetting;
use crate::probes::client;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Definition<'stated> {
    pub name: &'stated str,
    pub rules: &'stated [&'stated str],
    pub destinations: &'stated [&'stated str],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub delivery: String,
    pub alert: AlertIdentity,
    pub firing: bool,
    #[serde(deserialize_with = "moment")]
    pub since: Timestamp,
    #[serde(deserialize_with = "moment")]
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
    pub refused: Vec<(AlertIdentity, WebhookError)>,
    pub failures: Vec<(AlertIdentity, WebhookError)>,
}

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ALERTS]

impl MonitoringStore {
    pub async fn evaluate_series(
        &self,
        definition: &Definition<'_>,
        rule: &ThresholdRule,
        series: &[StoredSeries],
        read: impl Fn(&Sample) -> Option<f64>,
        through: Timestamp,
    ) -> Result<Vec<Alert<ThresholdState>>, StoreError> {
        let seen = sqlx::query_as::<_, (Json<BTreeMap<String, String>>, Json<(Timestamp, Option<f64>)>)>(
            "
            SELECT identity -> 'subject', evidence -> 'latest' FROM monitoring_alert
            WHERE identity ->> 'definition' = ? AND identity ->> 'rule' = ? AND through <= ? AND evidence ->> 'latest' IS NOT NULL AND ?
            ",
        );
        let seen = seen.bind(definition.name).bind(&rule.name).bind(UnixNanos::from(through)).bind(rule.bound == Bound::Absent).fetch_all(&self.database.reader().await?).await?;
        let mut subjects = seen.into_iter().map(|(Json(subject), Json((at, value)))| (subject, vec![(at, value.unwrap_or(f64::INFINITY))])).collect::<BTreeMap<_, Vec<_>>>();
        for held in series {
            subjects.entry(held.subject()).or_default().extend(held.samples.iter().filter_map(|sample| Some((sample.at, read(sample)?))));
        }
        let alerts = subjects.into_iter().map(|(subject, samples)| rule.evaluate(subject, samples, through));
        Ok(alerts.filter(|alert| alert.evidence.latest.is_some()).collect())
    }

    pub async fn record_alerts<E: Serialize>(&self, definition: &Definition<'_>, alerts: impl IntoIterator<Item = Alert<E>>, through: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        sqlx::query(
            "
            INSERT INTO monitoring_alert (identity, firing, since, through, evidence)
            SELECT json_object('definition', ?1 ->> 'name', 'rule', value ->> 'rule', 'subject', value -> 'subject'), value ->> 'firing', ?3, ?3, value -> 'evidence'
            FROM json_each(?2) WHERE value ->> 'firing' IS NOT NULL
            UNION ALL
            SELECT identity, NULL, ?3, ?3, evidence FROM monitoring_alert
            WHERE identity ->> 'definition' = ?1 ->> 'name' AND identity ->> 'rule' NOT IN (SELECT value FROM json_each(?1, '$.rules'))
            ON CONFLICT (identity) DO UPDATE SET
                firing = excluded.firing, since = iif(firing = excluded.firing, since, excluded.since), through = excluded.through, evidence = excluded.evidence
            WHERE excluded.through >= through
            ",
        )
        .bind(Json(definition))
        .bind(Json(alerts.into_iter().collect::<Vec<_>>()))
        .bind(UnixNanos::from(through))
        .execute(&mut *transaction)
        .await?;
        notify(transaction, definition).await
    }

    pub async fn end_subject(&self, definition: &Definition<'_>, subject: &BTreeMap<String, String>, through: Timestamp) -> Result<u64, StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        let ended = sqlx::query(
            "
            UPDATE monitoring_alert SET firing = NULL, since = ?3, through = ?3 WHERE identity ->> 'definition' = ?1 AND through <= ?3
                AND NOT EXISTS (SELECT key, value FROM json_each(?2) EXCEPT SELECT key, value FROM json_each(identity, '$.subject'))
            ",
        );
        let ended = ended.bind(definition.name).bind(Json(subject)).bind(UnixNanos::from(through)).execute(&mut *transaction).await?;
        notify(transaction, definition).await?;
        Ok(ended.rows_affected())
    }
}

async fn notify(mut transaction: Transaction<'_, Sqlite>, definition: &Definition<'_>) -> Result<(), StoreError> {
    sqlx::query(
        "
        WITH stated AS (SELECT value AS destination FROM json_each(?1, '$.destinations')), told AS (
            SELECT destination, item -> 'alert' AS alert FROM delivery WHERE topic = 'alerts'
            GROUP BY destination, alert HAVING max(sequence) = max(sequence) FILTER (WHERE item ->> 'firing')
        )
        INSERT INTO delivery (topic, destination, item)
        SELECT 'alerts', destination, json_object(
            'delivery', lower(hex(randomblob(16))), 'alert', json(identity), 'firing', json(iif(firing, 'true', 'false')), 'since', since, 'through', through, 'evidence', json(evidence)
        )
        FROM (SELECT destination FROM stated UNION SELECT destination FROM told) CROSS JOIN monitoring_alert
        WHERE identity ->> 'definition' = ?1 ->> 'name' AND (firing IS TRUE) <> ((destination, identity) IN told) AND (firing IS NOT TRUE OR destination IN stated);

        DELETE FROM monitoring_alert WHERE firing IS NULL;
        ",
    )
    .bind(Json(definition))
    .execute(&mut *transaction)
    .await?;
    Ok(transaction.commit().await?)
}

// --- [DELIVERY]

impl MonitoringStore {
    pub async fn pending(&self, destination: Option<&str>) -> Result<Vec<Queued<Notification>>, StoreError> { self.database.pending("alerts", destination).await }

    pub async fn acknowledge(&self, notification: &Queued<Notification>) -> Result<(), StoreError> {
        let superseded = sqlx::query(
            "
            DELETE FROM delivery WHERE (topic, destination, item -> 'alert') = (SELECT topic, destination, item -> 'alert' FROM delivery WHERE sequence = ?1)
                AND (sequence < ?1 OR sequence = ?1 AND NOT item ->> 'firing')
            ",
        );
        superseded.bind(notification.sequence).execute(self.database.writer().await?).await?;
        self.database.settle(notification.sequence).await
    }

    pub async fn deliver(&self, destination: &str, webhook: &Webhook) -> Result<Deliveries, StoreError> {
        let mut deliveries = Deliveries::default();
        for notification in self.pending(Some(destination)).await? {
            if deliveries.failures.iter().any(|(alert, _)| *alert == notification.item.alert) {
                continue;
            }
            match webhook.send(&notification.item).await {
                Ok(()) => deliveries.accepted += 1,
                Err(error @ WebhookError::Status { status: StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY, .. }) => {
                    deliveries.refused.push((notification.item.alert.clone(), error));
                }
                Err(error @ WebhookError::Status { status: StatusCode::CONFLICT | StatusCode::INTERNAL_SERVER_ERROR, .. }) => {
                    deliveries.failures.push((notification.item.alert, error));
                    continue;
                }
                Err(error) => {
                    deliveries.failures.push((notification.item.alert, error));
                    break;
                }
            }
            if let Err(error) = self.acknowledge(&notification).await {
                deliveries.failures.push((notification.item.alert, error.into()));
                break;
            }
        }
        Ok(deliveries)
    }
}

impl Webhook {
    pub fn new(endpoint: Url, timeout: Duration) -> Result<Self, InvalidSetting> { Ok(Self { client: client("webhook", &endpoint, &[], |client| client.timeout(timeout))?, endpoint }) }

    pub async fn send(&self, notification: &Notification) -> Result<(), WebhookError> {
        const LIMIT: usize = 4 * 1024;
        let request = self.client.post(self.endpoint.clone()).header("Idempotency-Key", &notification.delivery).json(notification);
        let mut answer = request.send().await.map_err(reqwest::Error::without_url)?;
        let (status, mut text) = (answer.status(), Vec::new());
        while !status.is_success()
            && text.len() < LIMIT
            && let Ok(Some(part)) = answer.chunk().await
        {
            text.extend_from_slice(&part);
        }
        text.truncate(LIMIT);
        let reason = Some(String::from_utf8_lossy(&text).trim().to_owned()).filter(|stated| !stated.is_empty());
        status.is_success().ok_or(WebhookError::Status { status, reason })
    }
}

fn moment<'text, D: Deserializer<'text>>(text: D) -> Result<Timestamp, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Stated {
        Stored(UnixNanos),
        Sent(Timestamp),
    }
    Stated::deserialize(text).map(|stated| match stated {
        Stated::Stored(at) => at.into(),
        Stated::Sent(at) => at,
    })
}
