use core::{ops::Range, time::Duration};
use std::{collections::BTreeMap, path::Path};

use futures::TryStreamExt;
use jiff::Timestamp;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use zirbana_telemetry::storage::{Database, Sample, StoredSeries, UnixNanos};

use crate::alerts::{Alert, AlertIdentity, Bound, ThresholdRule, ThresholdState};
use crate::objectives::{ObjectiveReport, ServiceLevelObjective};
use crate::probes::{Check, CheckResult, ProbeIdentity};
use crate::timing::format_duration;

// --- [MODULES] -------------------------------------------------------------------------

mod webhook;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    database: Database,
}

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
    pub since: Timestamp,
    pub through: Timestamp,
    pub evidence: serde_json::Value,
}

#[derive(Debug, Default)]
pub struct Deliveries {
    pub accepted: u64,
    pub refused: Vec<(AlertIdentity, WebhookError)>,
    pub failures: Vec<(AlertIdentity, WebhookError)>,
}

impl MonitoringStore {
    #[must_use]
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("schema.sql")) } }

    // --- [CHECKS]

    pub async fn retain(&self, age: Duration) -> Result<(), StoreError> { self.database.retain("checks", age).await }

    pub async fn retention(&self) -> Result<Duration, StoreError> { Ok(self.database.retention().await?.remove("checks").unwrap_or_default()) }

    pub async fn record_check(&self, Check { probe, started, elapsed, failure, certificate_expires, .. }: &Check<'_>) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        sqlx::query(
            "
            INSERT OR IGNORE INTO monitoring_probe (subject) VALUES (?1);
            INSERT OR REPLACE INTO monitoring_check (probe, started, elapsed, failure, certificate_expires) SELECT id, ?2, ?3, ?4, ?5 FROM monitoring_probe WHERE subject = ?1;
            DELETE FROM monitoring_check WHERE started < ?2 - (SELECT age FROM retention WHERE subject = 'checks') AND probe IN (SELECT id FROM monitoring_probe)
                AND NOT EXISTS (SELECT 1 FROM monitoring_alert JOIN monitoring_probe ON identity -> 'subject' = subject WHERE id = probe AND firing AND since <= started);
            DELETE FROM monitoring_probe WHERE NOT EXISTS (SELECT 1 FROM monitoring_check WHERE probe = id);
            ",
        )
        .bind(Json(BTreeMap::from(*probe)))
        .bind(UnixNanos::from(*started))
        .bind(i64::try_from(elapsed.as_nanos()).unwrap_or(i64::MAX))
        .bind(failure.as_ref().map(|failure| failure.kind.as_str()))
        .bind(certificate_expires.map(UnixNanos::from))
        .execute(&mut *transaction)
        .await?;
        Ok(transaction.commit().await?)
    }

    pub async fn results(&self, probe: ProbeIdentity<'_>, range: Range<Timestamp>) -> Result<Vec<CheckResult>, StoreError> {
        let rows = sqlx::query_as::<_, (UnixNanos, u64, Option<String>, Option<UnixNanos>)>(
            "
            SELECT started, elapsed, failure, certificate_expires FROM monitoring_check
            WHERE probe = (SELECT id FROM monitoring_probe WHERE subject = ?) AND started >= ? AND started < ? ORDER BY started
            ",
        );
        let readers = self.database.reader().await?;
        let rows = rows.bind(Json(BTreeMap::from(probe))).bind(UnixNanos::from(range.start)).bind(UnixNanos::from(range.end)).fetch(&readers);
        let results = rows.map_ok(|(started, elapsed, failure, expires)| CheckResult {
            started: started.into(),
            elapsed: Duration::from_nanos(elapsed),
            failure,
            certificate_expires: expires.map(Timestamp::from),
        });
        Ok(results.try_collect().await?)
    }

    pub async fn evaluate<'held>(&self, probe: ProbeIdentity<'held>, objective: &'held ServiceLevelObjective, through: Timestamp, now: Timestamp) -> Result<ObjectiveReport<'held>, StoreError> {
        (through <= now).ok_or_else(|| StoreError::Query(format!("objective end {through} is later than its evaluation at {now}")))?;
        let age = self.retention().await?;
        (objective.window <= age).ok_or_else(|| StoreError::Query(format!("a window of {} is longer than the {} the store keeps checks", format_duration(objective.window), format_duration(age))))?;
        Ok(objective.evaluate(probe, self.results(probe, objective.range(through)).await?, through))
    }

    // --- [ALERTS]

    pub async fn evaluate_series(
        &self,
        definition: &str,
        rule: &ThresholdRule,
        series: &[StoredSeries],
        value: impl Fn(&Sample) -> Option<f64>,
        through: Timestamp,
    ) -> Result<Vec<Alert<ThresholdState>>, StoreError> {
        let latest = sqlx::query_as::<_, (Json<BTreeMap<String, String>>, Json<(Timestamp, Option<f64>)>)>(
            "
            SELECT identity -> 'subject', evidence -> 'latest' FROM monitoring_alert
            WHERE identity ->> 'definition' = ? AND identity ->> 'rule' = ? AND through <= ? AND evidence ->> 'latest' IS NOT NULL AND ?
            ",
        );
        let latest = latest.bind(definition).bind(&rule.name).bind(UnixNanos::from(through)).bind(rule.bound == Bound::Absent).fetch_all(&self.database.reader().await?).await?;
        let mut subjects = latest.into_iter().map(|(Json(subject), Json((at, reading)))| (subject, vec![(at, reading.unwrap_or(f64::INFINITY))])).collect::<BTreeMap<_, Vec<_>>>();
        for measured in series {
            subjects.entry(measured.subject()).or_default().extend(measured.samples.iter().filter_map(|sample| value(sample).map(|reading| (sample.at, reading))));
        }
        Ok(subjects.into_iter().map(|(subject, samples)| rule.evaluate(subject, samples, through)).filter(|alert| alert.evidence.latest.is_some()).collect())
    }

    pub async fn record_alerts<E: Serialize>(&self, definition: &Definition<'_>, alerts: impl IntoIterator<Item = Alert<E>>, through: Timestamp) -> Result<(), StoreError> {
        let change = "
            INSERT INTO monitoring_alert (identity, firing, since, through, evidence)
            SELECT json_object('definition', ?1 ->> 'name', 'rule', value ->> 'rule', 'subject', value -> 'subject'), value ->> 'firing', ?3, ?3, value -> 'evidence'
            FROM json_each(?2) WHERE value ->> 'firing' IS NOT NULL
            UNION ALL
            SELECT identity, NULL, ?3, ?3, evidence FROM monitoring_alert
            WHERE identity ->> 'definition' = ?1 ->> 'name' AND identity ->> 'rule' NOT IN (SELECT value FROM json_each(?1, '$.rules'))
            ON CONFLICT (identity) DO UPDATE SET
                firing = excluded.firing, since = iif(firing = excluded.firing, since, excluded.since), through = excluded.through, evidence = excluded.evidence
            WHERE excluded.through >= through
        ";
        self.update_alerts(definition, change, alerts.into_iter().collect::<Vec<_>>(), through).await.map(drop)
    }

    pub async fn end_subject(&self, definition: &str, subject: &BTreeMap<String, String>, through: Timestamp) -> Result<u64, StoreError> {
        let change = "
            UPDATE monitoring_alert SET firing = NULL, since = ?3, through = ?3 WHERE identity ->> 'definition' = ?1 ->> 'name' AND through <= ?3
                AND NOT EXISTS (SELECT key, value FROM json_each(?2) EXCEPT SELECT key, value FROM json_each(identity, '$.subject'))
        ";
        self.update_alerts(&Definition { name: definition, rules: &[], destinations: &[] }, change, subject, through).await
    }

    async fn update_alerts(&self, definition: &Definition<'_>, statement: &'static str, parameters: impl Serialize, through: Timestamp) -> Result<u64, StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        let updated = sqlx::query(statement).bind(Json(definition)).bind(Json(parameters)).bind(UnixNanos::from(through)).execute(&mut *transaction).await?;
        sqlx::query(
            "
            WITH configured AS (SELECT value AS destination FROM json_each(?1, '$.destinations')), notified_firing AS (
                SELECT destination, item -> 'alert' AS alert FROM delivery WHERE topic = 'alerts'
                GROUP BY destination, alert HAVING max(sequence) = max(sequence) FILTER (WHERE item ->> 'firing')
            )
            INSERT INTO delivery (topic, destination, item)
            SELECT 'alerts', destination, json_object(
                'delivery', lower(hex(randomblob(16))), 'alert', json(identity), 'firing', json(iif(firing, 'true', 'false')),
                'since', strftime('%FT%T', since / 1000000000 - (since % 1000000000 < 0), 'unixepoch') || format('.%09dZ', (since % 1000000000 + 1000000000) % 1000000000),
                'through', strftime('%FT%T', through / 1000000000 - (through % 1000000000 < 0), 'unixepoch') || format('.%09dZ', (through % 1000000000 + 1000000000) % 1000000000),
                'evidence', json(evidence)
            )
            FROM (SELECT destination FROM configured UNION SELECT destination FROM notified_firing) CROSS JOIN monitoring_alert
            WHERE identity ->> 'definition' = ?1 ->> 'name' AND (firing IS TRUE) <> ((destination, identity) IN notified_firing) AND (firing IS NOT TRUE OR destination IN configured);

            DELETE FROM monitoring_alert WHERE firing IS NULL;
            ",
        )
        .bind(Json(definition))
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(updated.rows_affected())
    }

    // --- [DELIVERY]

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
            let settled = match webhook.send(&notification.item).await {
                Err(error @ WebhookError::Status { status: StatusCode::BAD_REQUEST | StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY, .. }) => {
                    deliveries.refused.push((notification.item.alert.clone(), error));
                    Ok(())
                }
                sent => sent.inspect(|()| deliveries.accepted += 1),
            };
            let settled = match settled {
                Ok(()) => self.acknowledge(&notification).await.map_err(WebhookError::from),
                unsent => unsent,
            };
            let Err(error) = settled else { continue };
            let can_continue_delivery = matches!(error, WebhookError::Status { status: StatusCode::CONFLICT | StatusCode::INTERNAL_SERVER_ERROR, .. });
            deliveries.failures.push((notification.item.alert, error));
            if !can_continue_delivery {
                break;
            }
        }
        Ok(deliveries)
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use webhook::{Webhook, WebhookError};
pub use zirbana_telemetry::storage::{Queued, StoreError};
