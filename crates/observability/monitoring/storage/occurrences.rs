use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::{Json, Text};
use sqlx::{FromRow, Row};
use sqlx_sqlite::SqliteRow;

use super::delivery::{DeliveryStatus, Destination, routes};
use super::{MonitoringStore, StoreError, UnixNanos, optional_time};
use crate::alerts::{AlertIdentity, AlertState, Coverage, Evaluation, Severity};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct History {
    pub alerts: Vec<Occurrence>,
    pub deliveries: Vec<DeliveryStatus>,
    pub silences: Vec<Silence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Occurrence {
    #[serde(rename = "occurrence")]
    pub id: String,
    pub alert: AlertIdentity,
    pub severity: Severity,
    pub state: AlertState,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub opened: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub through: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub acknowledged: Option<Timestamp>,
    pub evidence: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Silence {
    pub id: String,
    pub definition: String,
    pub rule: Option<String>,
    #[sqlx(json)]
    pub subject: BTreeMap<String, String>,
    #[sqlx(try_from = "UnixNanos")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
    #[sqlx(try_from = "UnixNanos")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub created: Timestamp,
    pub reason: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    // --- [EVALUATION]

    pub async fn observe<Evidence: Serialize>(&self, definition: &str, evaluation: &Evaluation<Evidence>, through: Timestamp, destinations: &[Destination<'_>]) -> Result<(), StoreError> {
        let Evaluation { rules, alerts, coverage } = evaluation;
        let unread = match coverage {
            Coverage::Except(subjects) => Some(Json(subjects)),
            Coverage::Continued => None,
        };
        let mut transaction = self.database.writer().await?.begin().await?;
        let accepted = sqlx::query(
            "
            INSERT INTO monitoring_evaluation (definition, through, continued) VALUES (?1, ?2, ?3)
            ON CONFLICT (definition) DO UPDATE SET through = excluded.through, continued = excluded.continued WHERE excluded.through > through OR (excluded.through = through AND continued)
            ",
        );
        if accepted.bind(definition).bind(UnixNanos::from(through)).bind(unread.is_none()).execute(&mut *transaction).await?.rows_affected() == 0 {
            return Ok(transaction.rollback().await?);
        }
        let record = sqlx::query(
            "
            INSERT INTO monitoring_observation (definition, rule, subject, state, severity, evidence, through, routes)
            SELECT ?1, value ->> 'rule', value -> 'subject', value ->> 'state', value ->> 'severity', value -> 'evidence', ?2, ?6
            FROM json_each(?5) WHERE value ->> 'rule' IN (SELECT value FROM json_each(?3));
            DELETE FROM monitoring_condition
            WHERE ?4 IS NOT NULL AND definition = ?1 AND through < ?2 AND (rule NOT IN (SELECT value FROM json_each(?3)) OR NOT EXISTS (
                SELECT 1 FROM json_each(?4) AS unread WHERE NOT EXISTS (
                    SELECT 1 FROM json_each(unread.value) AS part WHERE NOT EXISTS (
                        SELECT 1 FROM json_each(monitoring_condition.subject) AS label
                        WHERE label.key = part.key AND substr(label.value || '/', 1, length(part.value) + 1) = part.value || '/'
                    )
                )
            ));
            UPDATE monitoring_occurrence SET through = ?2, state = iif(EXISTS (
                SELECT 1 FROM monitoring_condition AS condition
                WHERE (condition.definition, condition.rule, condition.subject) = (monitoring_occurrence.definition, monitoring_occurrence.rule, monitoring_occurrence.subject)
            ), 'undetermined', 'clear')
            WHERE ?4 IS NOT NULL AND definition = ?1 AND through < ?2 AND state <> 'clear';
            ",
        );
        let record = record.bind(definition).bind(UnixNanos::from(through)).bind(Json(rules)).bind(unread).bind(Json(alerts)).bind(Json(routes(destinations)));
        record.execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }

    pub async fn retain_definitions(&self, parent: &str, names: &BTreeSet<String>, through: Timestamp) -> Result<(), StoreError> {
        let retired = sqlx::query_scalar::<_, String>(
            "
            SELECT DISTINCT definition FROM monitoring_condition
            WHERE substr(definition, 1, length(?1) + 1) = ?1 || '/' AND substr(definition, length(?1) + 2) NOT IN (SELECT value FROM json_each(?2))
            ",
        );
        for definition in retired.bind(parent).bind(Json(names)).fetch_all(&self.database.reader().await?).await? {
            self.observe(&definition, &Evaluation::<()>::default(), through, &[]).await?;
        }
        Ok(())
    }

    pub async fn end_subject(&self, definition: &str, subject: &BTreeMap<String, String>, through: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        let end = sqlx::query(
            "
            UPDATE monitoring_occurrence SET state = 'clear', through = ?3
            WHERE definition = ?1 AND state <> 'clear' AND NOT EXISTS (SELECT 1 FROM monitoring_evaluation WHERE definition = ?1 AND through > ?3)
                AND NOT EXISTS (SELECT key, value FROM json_each(?2) EXCEPT SELECT key, value FROM json_each(subject));
            DELETE FROM monitoring_condition
            WHERE definition = ?1 AND NOT EXISTS (SELECT 1 FROM monitoring_evaluation WHERE definition = ?1 AND through > ?3)
                AND NOT EXISTS (SELECT key, value FROM json_each(?2) EXCEPT SELECT key, value FROM json_each(subject));
            ",
        );
        end.bind(definition).bind(Json(subject)).bind(UnixNanos::from(through)).execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }

    // --- [HISTORY]

    pub async fn history(&self, active: bool, since: Option<Timestamp>, limit: NonZero<u32>, now: Timestamp) -> Result<History, StoreError> {
        let mut snapshot = self.database.reader().await?.begin().await?;
        let alerts =
            sqlx::query_as::<_, Occurrence>("SELECT * FROM monitoring_occurrence WHERE (NOT ?1 OR state <> 'clear') AND (?2 IS NULL OR through >= ?2) ORDER BY through DESC, occurrence LIMIT ?3");
        let alerts = alerts.bind(active).bind(since.map(UnixNanos::from)).bind(limit.get()).fetch_all(&mut *snapshot).await?;
        let deliveries =
            sqlx::query_as("SELECT *, max(available, ifnull(lease, available)) AS retry_at FROM monitoring_delivery WHERE occurrence IN (SELECT value FROM json_each(?)) ORDER BY sequence");
        let deliveries = deliveries.bind(Json(alerts.iter().map(|alert| &alert.id).collect::<Vec<_>>())).fetch_all(&mut *snapshot).await?;
        let silences = sqlx::query_as("SELECT * FROM monitoring_silence WHERE until > ? ORDER BY until, id").bind(UnixNanos::from(now)).fetch_all(&mut *snapshot).await?;
        Ok(History { alerts, deliveries, silences })
    }

    pub async fn acknowledge_alert(&self, occurrence: &str, now: Timestamp) -> Result<Option<Occurrence>, StoreError> {
        let acknowledge = sqlx::query_as("UPDATE monitoring_occurrence SET acknowledged = ifnull(acknowledged, ?2) WHERE occurrence = ?1 AND state <> 'clear' RETURNING *");
        Ok(acknowledge.bind(occurrence).bind(UnixNanos::from(now)).fetch_optional(self.database.writer().await?).await?)
    }

    pub async fn silence(&self, definition: &str, rule: Option<&str>, subject: &BTreeMap<String, String>, until: Timestamp, now: Timestamp, reason: Option<&str>) -> Result<Silence, StoreError> {
        let silence = sqlx::query_as("INSERT INTO monitoring_silence (definition, rule, subject, until, created, reason) VALUES (?1, ?2, ?3, ?4, ?5, ?6) RETURNING *");
        let silence = silence.bind(definition).bind(rule).bind(Json(subject)).bind(UnixNanos::from(until)).bind(UnixNanos::from(now)).bind(reason);
        Ok(silence.fetch_one(self.database.writer().await?).await?)
    }
}

impl FromRow<'_, SqliteRow> for AlertIdentity {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let Json(subject) = row.try_get("subject")?;
        Ok(Self { definition: row.try_get("definition")?, rule: row.try_get("rule")?, subject })
    }
}

impl FromRow<'_, SqliteRow> for Occurrence {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let (Text(severity), Text(state)) = (row.try_get("severity")?, row.try_get("state")?);
        let Json(evidence) = row.try_get("evidence")?;
        Ok(Self {
            id: row.try_get("occurrence")?,
            alert: AlertIdentity::from_row(row)?,
            severity,
            state,
            opened: row.try_get::<UnixNanos, _>("opened")?.into(),
            through: row.try_get::<UnixNanos, _>("through")?.into(),
            acknowledged: optional_time(row, "acknowledged")?,
            evidence,
        })
    }
}
