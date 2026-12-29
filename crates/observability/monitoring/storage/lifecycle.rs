use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{FromRow, types::Json};
use sqlx_sqlite::SqliteConnection;
use zirbana_telemetry::storage::{Sample, StoredSeries, UnixNanos};

use super::delivery::enqueue;
use super::{Destination, MonitoringStore, Notification, StoreError};
use crate::alerts::{Alert, AlertIdentity, Bound, Severity, ThresholdRule, ThresholdState};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub rule: String,
    pub subject: BTreeMap<String, String>,
    pub firing: Option<bool>,
    pub severity: Severity,
    pub evidence: Value,
}

impl Observation {
    pub fn from_alert<E: Serialize>(Alert { rule, subject, firing, evidence }: Alert<E>, severity: Severity) -> Result<Self, serde_json::Error> {
        Ok(Self { rule, subject, firing, severity, evidence: serde_json::to_value(evidence)? })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Evaluation {
    pub rules: BTreeSet<String>,
    pub complete: BTreeSet<String>,
    pub observations: Vec<Observation>,
}

#[derive(Debug, Serialize, Deserialize)]
pub enum EvaluationPage {
    Observed(Vec<Observation>),
    Complete,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Occurrence {
    #[serde(rename = "occurrence")]
    pub id: String,
    pub alert: AlertIdentity,
    pub severity: Severity,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub opened: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub through: Timestamp,
    pub firing: Option<bool>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub recovered: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub acknowledged: Option<Timestamp>,
    pub evidence: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Silence {
    pub id: String,
    pub definition: String,
    pub rule: Option<String>,
    pub subject: BTreeMap<String, String>,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub created: Timestamp,
    pub reason: Option<String>,
}

#[derive(FromRow)]
struct OccurrenceRow {
    occurrence: String,
    #[sqlx(json)]
    identity: AlertIdentity,
    #[sqlx(json)]
    severity: Severity,
    opened: UnixNanos,
    through: UnixNanos,
    firing: Option<bool>,
    recovered: Option<UnixNanos>,
    acknowledged: Option<UnixNanos>,
    #[sqlx(json)]
    evidence: Value,
}

impl OccurrenceRow {
    fn into_occurrence(self) -> Occurrence {
        let Self { occurrence, identity, severity, opened, through, firing, recovered, acknowledged, evidence } = self;
        Occurrence {
            id: occurrence,
            alert: identity,
            severity,
            opened: opened.into(),
            through: through.into(),
            firing,
            recovered: recovered.map(Timestamp::from),
            acknowledged: acknowledged.map(Timestamp::from),
            evidence,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    // --- [EVALUATION]

    pub async fn thresholds(
        &self,
        definition: &str,
        rule: &ThresholdRule,
        series: &[StoredSeries],
        value: impl Fn(&Sample) -> Option<f64>,
        through: Timestamp,
    ) -> Result<Vec<Alert<ThresholdState>>, StoreError> {
        let prior = sqlx::query_as::<_, (Json<BTreeMap<String, String>>, Option<Json<(Timestamp, Option<f64>)>>)>(
            "SELECT identity -> 'subject', evidence -> 'latest' FROM monitoring_condition
             WHERE ?4 AND identity ->> 'definition' = ?1 AND identity ->> 'rule' = ?2 AND through <= ?3 AND evidence ->> 'latest' IS NOT NULL
             UNION ALL
             SELECT identity -> 'subject', NULL FROM monitoring_occurrence
             WHERE NOT ?4 AND recovered IS NULL AND identity ->> 'definition' = ?1 AND identity ->> 'rule' = ?2 AND through <= ?3",
        )
        .bind(definition)
        .bind(&rule.name)
        .bind(UnixNanos::from(through))
        .bind(rule.bound == Bound::Absent)
        .fetch_all(&self.database.reader().await?)
        .await?;
        let mut subjects = prior
            .into_iter()
            .map(|(Json(subject), latest)| (subject, latest.map(|Json((at, reading))| (at, reading.unwrap_or(f64::INFINITY))).into_iter().collect::<Vec<_>>()))
            .collect::<BTreeMap<_, _>>();
        for measured in series {
            subjects.entry(measured.subject()).or_default().extend(measured.samples.iter().filter_map(|sample| value(sample).map(|reading| (sample.at, reading))));
        }
        Ok(subjects.into_iter().map(|(subject, samples)| rule.evaluate(subject, samples, through)).filter(|alert| rule.bound != Bound::Absent || alert.evidence.latest.is_some()).collect())
    }

    pub async fn retain_definitions(&self, parent: &str, names: &BTreeSet<String>, through: Timestamp) -> Result<(), StoreError> {
        let retired = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT identity ->> 'definition' AS definition FROM monitoring_condition
             WHERE substr(definition, 1, length(?1) + 1) = ?1 || '/' AND substr(definition, length(?1) + 2) NOT IN (SELECT value FROM json_each(?2))",
        );
        for name in retired.bind(parent).bind(Json(names)).fetch_all(&self.database.reader().await?).await? {
            self.observe(&name, Evaluation::default(), through, &[]).await?;
        }
        Ok(())
    }

    pub async fn observe(&self, definition: &str, Evaluation { rules, complete, observations }: Evaluation, through: Timestamp, destinations: &[Destination<'_>]) -> Result<(), StoreError> {
        let mut connection = self.database.writer().await?.begin().await?;
        if !advance(&mut connection, definition, through, None, false).await? {
            return Ok(connection.rollback().await?);
        }
        record(&mut connection, definition, observations.into_iter().filter(|entry| rules.contains(&entry.rule)), through, destinations).await?;
        let ends = |rule: &str| !rules.contains(rule) || complete.contains(rule);
        while !retire(&mut connection, definition, through, ends).await? {}
        sqlx::query(
            "DELETE FROM monitoring_condition WHERE identity ->> 'definition' = ?1 AND
                (identity ->> 'rule' NOT IN (SELECT value FROM json_each(?2)) OR
                 (through < ?3 AND identity ->> 'rule' IN (SELECT value FROM json_each(?4))))",
        )
        .bind(definition)
        .bind(Json(rules))
        .bind(UnixNanos::from(through))
        .bind(Json(complete))
        .execute(&mut *connection)
        .await?;
        Ok(connection.commit().await?)
    }

    pub async fn observe_page(&self, definition: &str, rule: &str, page: EvaluationPage, through: Timestamp, destinations: &[Destination<'_>]) -> Result<(), StoreError> {
        let writer = self.database.writer().await?;
        loop {
            let mut connection = writer.begin().await?;
            if !advance(&mut connection, definition, through, Some(rule), matches!(page, EvaluationPage::Complete)).await? {
                break Ok(connection.rollback().await?);
            }
            match page {
                EvaluationPage::Observed(entries) => {
                    record(&mut connection, definition, entries.into_iter().filter(|entry| entry.rule == rule), through, destinations).await?;
                    break Ok(connection.commit().await?);
                }
                EvaluationPage::Complete if retire(&mut connection, definition, through, |_| true).await? => {
                    sqlx::query("DELETE FROM monitoring_condition WHERE identity ->> 'definition' = ?1 AND through < ?2")
                        .bind(definition)
                        .bind(UnixNanos::from(through))
                        .execute(&mut *connection)
                        .await?;
                    break Ok(connection.commit().await?);
                }
                EvaluationPage::Complete => connection.commit().await?,
            }
        }
    }

    pub async fn end_observation_subject(&self, definition: &str, subject: &BTreeMap<String, String>, through: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.database.writer().await?.begin().await?;
        let forget = sqlx::query_scalar::<_, String>(
            "DELETE FROM monitoring_condition WHERE identity ->> 'definition' = ?1
                AND NOT EXISTS (SELECT 1 FROM monitoring_evaluation WHERE definition = ?1 AND through > ?3)
                AND NOT EXISTS (SELECT key, value FROM json_each(?2) EXCEPT SELECT key, value FROM json_each(identity, '$.subject'))
             RETURNING identity",
        );
        let subjects = forget.bind(definition).bind(Json(subject)).bind(UnixNanos::from(through)).fetch_all(&mut *transaction).await?;
        let recover = sqlx::query_as::<_, (String, Json<AlertIdentity>, Json<Severity>, Json<Value>)>(
            "UPDATE monitoring_occurrence SET through = ?2, recovered = ?2, firing = FALSE
             WHERE identity IN (SELECT value FROM json_each(?1)) AND recovered IS NULL
             RETURNING occurrence, identity, severity, evidence",
        );
        let ended = recover.bind(Json(subjects)).bind(UnixNanos::from(through)).fetch_all(&mut *transaction).await?;
        for (occurrence, Json(alert), Json(severity), Json(evidence)) in ended {
            let notification = Notification { delivery: String::new(), occurrence, severity, alert, firing: false, since: through, through, evidence };
            enqueue(&mut transaction, &notification, &[]).await?;
        }
        Ok(transaction.commit().await?)
    }

    // --- [OCCURRENCES]

    pub async fn retain_alerts(&self, age: Duration, now: Timestamp) -> Result<(), StoreError> {
        let expired = now.saturating_sub(age).unwrap_or(Timestamp::MIN);
        let remove = sqlx::query(
            "DELETE FROM monitoring_occurrence WHERE recovered < ?1 AND NOT EXISTS (
                 SELECT 1 FROM monitoring_delivery WHERE occurrence = monitoring_occurrence.occurrence AND pending
             );
             DELETE FROM monitoring_silence WHERE until < ?1;",
        );
        remove.bind(UnixNanos::from(expired)).execute(self.database.writer().await?).await?;
        Ok(())
    }

    pub async fn occurrences(&self, active: bool, since: Option<Timestamp>, limit: NonZero<u32>) -> Result<Vec<Occurrence>, StoreError> {
        let rows = sqlx::query_as(
            "SELECT occurrence, identity, severity, opened, through, firing, recovered, acknowledged, evidence FROM monitoring_occurrence
             WHERE (NOT ?1 OR recovered IS NULL) AND (?2 IS NULL OR through >= ?2) ORDER BY through DESC, occurrence LIMIT ?3",
        );
        let rows = rows.bind(active).bind(since.map(UnixNanos::from)).bind(limit.get()).fetch_all(&self.database.reader().await?).await?;
        Ok(rows.into_iter().map(OccurrenceRow::into_occurrence).collect())
    }

    pub async fn acknowledge_alert(&self, occurrence: &str, now: Timestamp) -> Result<Option<Occurrence>, StoreError> {
        let changed = sqlx::query_as(
            "UPDATE monitoring_occurrence SET acknowledged = coalesce(acknowledged, ?2) WHERE occurrence = ?1 AND recovered IS NULL
             RETURNING occurrence, identity, severity, opened, through, firing, recovered, acknowledged, evidence",
        );
        let changed = changed.bind(occurrence).bind(UnixNanos::from(now)).fetch_optional(self.database.writer().await?).await?;
        Ok(changed.map(OccurrenceRow::into_occurrence))
    }

    // --- [SILENCES]

    pub async fn silence(&self, definition: &str, rule: Option<&str>, subject: &BTreeMap<String, String>, until: Timestamp, now: Timestamp, reason: Option<&str>) -> Result<Silence, StoreError> {
        let id = sqlx::query_scalar("INSERT INTO monitoring_silence VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, ?6) RETURNING id");
        let id = id.bind(definition).bind(rule).bind(Json(subject)).bind(UnixNanos::from(until)).bind(UnixNanos::from(now)).bind(reason).fetch_one(self.database.writer().await?).await?;
        Ok(Silence { id, definition: definition.to_owned(), rule: rule.map(str::to_owned), subject: subject.clone(), until, created: now, reason: reason.map(str::to_owned) })
    }

    pub async fn silences(&self, now: Timestamp) -> Result<Vec<Silence>, StoreError> {
        let rows = sqlx::query_as::<_, (String, String, Option<String>, Json<BTreeMap<String, String>>, UnixNanos, UnixNanos, Option<String>)>(
            "SELECT id, definition, rule, subject, until, created, reason FROM monitoring_silence WHERE until > ?1 ORDER BY until, id",
        );
        let rows = rows.bind(UnixNanos::from(now)).fetch_all(&self.database.reader().await?).await?;
        Ok(rows
            .into_iter()
            .map(|(id, definition, rule, Json(subject), until, created, reason)| Silence { id, definition, rule, subject, until: until.into(), created: created.into(), reason })
            .collect())
    }
}

async fn advance(connection: &mut SqliteConnection, definition: &str, through: Timestamp, page_rule: Option<&str>, finishing: bool) -> Result<bool, StoreError> {
    let epoch = sqlx::query(
        "INSERT INTO monitoring_evaluation (definition, through, page_rule, finishing) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (definition) DO UPDATE SET through = excluded.through, page_rule = excluded.page_rule, finishing = excluded.finishing
         WHERE excluded.through > through OR (excluded.through = through AND excluded.page_rule = page_rule AND excluded.finishing >= finishing)",
    );
    Ok(epoch.bind(definition).bind(UnixNanos::from(through)).bind(page_rule).bind(finishing).execute(connection).await?.rows_affected() != 0)
}

async fn record(connection: &mut SqliteConnection, definition: &str, entries: impl Iterator<Item = Observation>, through: Timestamp, destinations: &[Destination<'_>]) -> Result<(), StoreError> {
    let observed = entries
        .map(|entry| (AlertIdentity { definition: definition.to_owned(), rule: entry.rule, subject: entry.subject }, (entry.firing, entry.severity, entry.evidence)))
        .collect::<BTreeMap<_, _>>();
    for (alert, (firing, severity, evidence)) in observed {
        let changed = sqlx::query(
            "INSERT INTO monitoring_condition (identity, through, evidence) VALUES (?1, ?2, ?3)
             ON CONFLICT (identity) DO UPDATE SET through = excluded.through, evidence = excluded.evidence WHERE excluded.through > through",
        )
        .bind(Json(&alert))
        .bind(UnixNanos::from(through))
        .bind(Json(&evidence))
        .execute(&mut *connection)
        .await?;
        if changed.rows_affected() != 0 {
            transition(connection, alert, (firing, severity, evidence), through, destinations).await?;
        }
    }
    Ok(())
}

async fn retire(connection: &mut SqliteConnection, definition: &str, through: Timestamp, ends: impl Fn(&str) -> bool) -> Result<bool, StoreError> {
    const BATCH: u32 = 100;
    let missing = sqlx::query_as::<_, (Json<AlertIdentity>, Json<Severity>, Json<Value>)>(
        "SELECT identity, severity, evidence FROM monitoring_occurrence
         WHERE recovered IS NULL AND identity ->> 'definition' = ? AND through < ? LIMIT ?",
    )
    .bind(definition)
    .bind(UnixNanos::from(through))
    .bind(BATCH)
    .fetch_all(&mut *connection)
    .await?;
    let finished = missing.len() < BATCH as usize;
    for (Json(alert), Json(severity), Json(evidence)) in missing {
        let firing = ends(&alert.rule).then_some(false);
        transition(connection, alert, (firing, severity, evidence), through, &[]).await?;
    }
    Ok(finished)
}

async fn transition(
    connection: &mut SqliteConnection,
    alert: AlertIdentity,
    (observed_firing, observed_severity, evidence): (Option<bool>, Severity, Value),
    through: Timestamp,
    destinations: &[Destination<'_>],
) -> Result<(), StoreError> {
    let statement = match observed_firing {
        Some(true) => sqlx::query_as::<_, (String, UnixNanos, bool, Json<Severity>)>(
            "INSERT INTO monitoring_occurrence (occurrence, identity, severity, opened, through, firing, evidence)
             VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?3, TRUE, ?4)
             ON CONFLICT (identity) WHERE recovered IS NULL DO UPDATE SET severity = excluded.severity, through = excluded.through, firing = TRUE, evidence = excluded.evidence
             RETURNING occurrence, opened, firing, severity",
        ),
        Some(false) => sqlx::query_as(
            "UPDATE monitoring_occurrence SET through = ?3, recovered = ?3, firing = FALSE, evidence = ?4 WHERE identity = ?1 AND recovered IS NULL RETURNING occurrence, recovered, firing, severity",
        ),
        None => {
            sqlx::query("UPDATE monitoring_occurrence SET through = ?2, firing = NULL, evidence = ?3 WHERE identity = ?1 AND recovered IS NULL")
                .bind(Json(&alert))
                .bind(UnixNanos::from(through))
                .bind(Json(&evidence))
                .execute(connection)
                .await?;
            return Ok(());
        }
    };
    let changed = statement.bind(Json(&alert)).bind(Json(observed_severity)).bind(UnixNanos::from(through)).bind(Json(&evidence)).fetch_optional(&mut *connection).await?;
    let notification = changed.map(|(occurrence, since, firing, Json(severity))| Notification { delivery: String::new(), occurrence, severity, alert, firing, since: since.into(), through, evidence });
    OptionFuture::from(notification.as_ref().map(|notice| enqueue(connection, notice, destinations))).await.unwrap_or(Ok(()))
}
