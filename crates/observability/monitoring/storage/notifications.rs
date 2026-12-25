use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, VecDeque};

use jiff::Timestamp;
use reqwest::{Client, Response, StatusCode, Url};
use serde::{Deserialize, Deserializer, Serialize};
use sqlx::types::Json;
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
pub enum WebhookError {
    #[error("send an alert notification")]
    Transport(#[from] reqwest::Error),
    #[error("the alert receiver returned HTTP {status}{}", reason.as_deref().map_or_else(String::new, |text| format!(": {text}")))]
    Status { status: StatusCode, reason: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affected {
    Notification,
    Alert,
    Receiver,
}

impl WebhookError {
    #[must_use]
    pub fn affects(&self) -> Affected {
        match self {
            Self::Transport(_) => Affected::Receiver,
            Self::Status { status, .. } => match *status {
                StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY => Affected::Notification,
                StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED
                | StatusCode::GONE
                | StatusCode::TOO_MANY_REQUESTS
                | StatusCode::BAD_GATEWAY
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT => Affected::Receiver,
                status if status.is_redirection() => Affected::Receiver,
                _ => Affected::Alert,
            },
        }
    }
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
            WHERE definition = ? AND identity ->> 'rule' = ? AND through <= ? AND evidence ->> 'latest' IS NOT NULL AND ?
            ",
        );
        let seen = seen.bind(definition.name).bind(&rule.name).bind(UnixNanos::from(through)).bind(rule.bound == Bound::Absent).fetch_all(&self.database.reader().await?).await?;
        let mut subjects = seen.into_iter().map(|(Json(subject), Json((at, value)))| (subject, vec![(at, value.unwrap_or(f64::INFINITY))])).collect::<BTreeMap<_, _>>();
        for StoredSeries { name, resource, attributes, samples, .. } in series {
            let labels = resource.iter().chain(attributes).map(|(key, value)| (key.clone(), value.as_str().map_or_else(|| value.to_string(), str::to_owned)));
            let subject = iter::once(("metric".to_owned(), name.clone())).chain(labels).collect();
            let samples = samples.iter().filter_map(|sample| Some((sample.at, read(sample).filter(|value| !value.is_nan())?)));
            subjects.entry(subject).or_default().extend(samples);
        }
        Ok(subjects.into_iter().filter(|(_, samples)| !samples.is_empty()).map(|(subject, samples)| rule.evaluate(subject, samples, through)).collect())
    }

    pub async fn record_alerts<E: Serialize>(&self, definition: &Definition<'_>, alerts: impl IntoIterator<Item = Alert<E>>, through: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        sqlx::query(
            "
            INSERT INTO monitoring_alert (identity, definition, firing, since, through, evidence)
            SELECT value -> 'identity', ?1 ->> 'name', value ->> 'firing', ?3, ?3, value -> 'evidence' FROM json_each(?2) WHERE value ->> 'firing' IS NOT NULL
            UNION ALL
            SELECT identity, definition, FALSE, ?3, ?3, evidence FROM monitoring_alert
            WHERE definition = ?1 ->> 'name' AND identity ->> 'rule' NOT IN (SELECT value FROM json_each(?1, '$.rules'))
            ON CONFLICT (identity) DO UPDATE SET
                definition = excluded.definition, firing = excluded.firing, since = iif(firing = excluded.firing, since, excluded.since), through = excluded.through, evidence = excluded.evidence
            WHERE excluded.through >= through;

            WITH stated AS (SELECT value AS destination FROM json_each(?1, '$.destinations')), told AS (
                SELECT destination, item -> 'alert' AS alert FROM delivery WHERE topic = 'alerts'
                GROUP BY destination, alert HAVING max(sequence) = max(sequence) FILTER (WHERE item ->> 'firing')
            )
            INSERT INTO delivery (topic, destination, item)
            SELECT 'alerts', destination, json_object(
                'delivery', lower(hex(randomblob(16))), 'alert', json(identity), 'firing', json(iif(firing, 'true', 'false')), 'since', since, 'through', through, 'evidence', json(evidence)
            )
            FROM (SELECT destination FROM stated UNION SELECT destination FROM told) CROSS JOIN monitoring_alert
            WHERE definition = ?1 ->> 'name' AND firing <> ((destination, identity) IN told) AND (NOT firing OR destination IN stated);

            DELETE FROM monitoring_alert WHERE NOT firing AND definition = ?1 ->> 'name' AND identity ->> 'rule' NOT IN (SELECT value FROM json_each(?1, '$.rules'));
            ",
        )
        .bind(Json(definition))
        .bind(Json(alerts.into_iter().collect::<Vec<_>>()))
        .bind(UnixNanos::from(through))
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }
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
        let mut owed = VecDeque::from(self.pending(Some(destination)).await?);
        while let Some(notification) = owed.pop_front() {
            match webhook.send(&notification.item).await.map_err(|error| (error.affects(), error)) {
                Ok(()) => {
                    self.acknowledge(&notification).await?;
                    deliveries.accepted += 1;
                }
                Err((Affected::Notification, error)) => {
                    self.acknowledge(&notification).await?;
                    deliveries.refused.push((notification.item.alert, error));
                }
                Err((affected, error)) => {
                    owed.retain(|later| affected == Affected::Alert && later.item.alert != notification.item.alert);
                    deliveries.failures.push((notification.item.alert, error));
                }
            }
        }
        Ok(deliveries)
    }
}

impl Webhook {
    pub fn new(endpoint: Url, timeout: Duration) -> Result<Self, InvalidSetting> { Ok(Self { client: client("webhook", &endpoint, |client| client.timeout(timeout))?, endpoint }) }

    pub async fn send(&self, notification: &Notification) -> Result<(), WebhookError> {
        let request = self.client.post(self.endpoint.clone()).header("Idempotency-Key", &notification.delivery).json(notification);
        let answer = request.send().await.map_err(reqwest::Error::without_url)?;
        match answer.status() {
            status if status.is_success() => Ok(()),
            status => Err(WebhookError::Status { status, reason: reason(answer).await }),
        }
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

async fn reason(mut answer: Response) -> Option<String> {
    const LIMIT: usize = 4 * 1024;
    let mut text = Vec::new();
    while text.len() < LIMIT
        && let Ok(Some(part)) = answer.chunk().await
    {
        text.extend_from_slice(&part);
    }
    text.truncate(LIMIT);
    Some(String::from_utf8_lossy(&text).trim().to_owned()).filter(|text| !text.is_empty())
}
