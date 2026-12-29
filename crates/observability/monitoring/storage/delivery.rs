use core::{fmt, num::NonZero, ops::ControlFlow, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sqlx::{Row, types::Json};
use sqlx_sqlite::{SqliteConnection, SqliteRow};
use tokio::time::Instant;

use super::lifecycle::Occurrence;
use super::receiver::{DeliveryError, Receiver, SlackProgress};
use super::{MonitoringStore, Notification, StoreError, UnixNanos};
use crate::alerts::{AlertIdentity, Severity};

// --- [TYPES] ---------------------------------------------------------------------------

pub struct Destination<'held> {
    pub name: &'held str,
    pub receiver: Receiver,
    pub minimum: Severity = Severity::Info,
    pub limit: NonZero<u32> = const { NonZero::new(64).unwrap() },
    pub on_slack_retry: Option<&'held (dyn Fn(SlackRetry) + Sync)> = None,
}

impl fmt::Debug for Destination<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.debug_struct("Destination").field("name", &self.name).field("receiver", &self.receiver).field("minimum", &self.minimum).field("limit", &self.limit).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("Slack may already have posted part {part} of delivery {delivery} for occurrence {occurrence}. Resending it to `{receiver}` may cause a duplicate.")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SlackRetry {
    pub receiver: String,
    pub delivery: String,
    pub occurrence: String,
    pub part: u32,
}

impl SlackRetry {
    fn warn(self) {
        tracing::warn!("{self}");
    }
}

#[derive(Debug, Default)]
pub struct DeliveryReport {
    pub accepted: u64,
    pub failures: Vec<DeliveryFailure>,
}

#[derive(Debug, thiserror::Error)]
#[error("deliver alert `{}` to `{receiver}` · {source}{}{}", alert.rule, slack_progress(*completed_parts, *uncertain_part), retry_at.map_or_default(|at| format!(" · retry at {at}")))]
pub struct DeliveryFailure {
    pub alert: AlertIdentity,
    pub occurrence: String,
    pub receiver: String,
    pub completed_parts: u32,
    pub uncertain_part: Option<u32>,
    pub retry_at: Option<Timestamp>,
    pub source: DeliveryError,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DeliveryStatus {
    pub occurrence: String,
    pub delivery: String,
    pub receiver: String,
    pub endpoint_id: String,
    pub firing: bool,
    pub attempts: u64,
    pub completed_parts: u32,
    pub uncertain_part: Option<u32>,
    pub uncertain: bool,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub accepted: Option<Timestamp>,
    pub provider: Option<String>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub refused: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub suppressed: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub retry_at: Option<Timestamp>,
    pub failure: Option<String>,
}

impl DeliveryStatus {
    #[must_use]
    pub fn slack_progress(&self) -> impl fmt::Display { slack_progress(self.completed_parts, self.uncertain_part) }
}

#[derive(Debug)]
pub struct DeliveryAttempt {
    pub started: Timestamp,
    pub finished: Option<Timestamp>,
    pub completed_parts: u32,
    pub uncertain_part: Option<u32>,
    pub resent_part: Option<u32>,
    pub provider: Option<String>,
    pub failure: Option<String>,
    pub uncertain: bool,
    pub retry_at: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn slack_progress(completed: u32, uncertain: Option<u32>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        NonZero::new(completed).map_or(Ok(()), |part| write!(out, " · Slack confirmed through part {part}"))?;
        uncertain.map_or(Ok(()), |part| write!(out, " · Slack part {part} has an unknown outcome. Retrying may duplicate it."))
    })
}

pub(super) async fn enqueue(connection: &mut SqliteConnection, notification: &Notification, destinations: &[Destination<'_>]) -> Result<(), StoreError> {
    let routes = destinations
        .iter()
        .rev()
        .unique_by(|held| held.name)
        .filter(|held| notification.firing && held.minimum <= notification.severity)
        .map(|held| (held.name, &held.receiver.endpoint))
        .collect::<Vec<_>>();
    sqlx::query(
        "
        INSERT INTO monitoring_delivery (occurrence, receiver, endpoint, firing, notification, available, mute_firing)
        SELECT ?1, receiver, endpoint, ?2, json_set(?3, '$.delivery', lower(hex(randomblob(16))), '$.severity', severity), ?4,
               NOT ?2 AND EXISTS (
                   SELECT 1 FROM monitoring_suppression
                   WHERE occurrence = ?1 AND began <= ?4 AND (ended IS NULL OR ended > ?4)
               )
        FROM (
            SELECT value ->> 0 AS receiver, value ->> 1 AS endpoint, ?3 ->> 'severity' AS severity FROM json_each(?5)
            UNION ALL
            SELECT receiver, endpoint, notification ->> 'severity' FROM monitoring_delivery WHERE occurrence = ?1 AND firing AND NOT ?2
        ) WHERE TRUE
        ON CONFLICT (occurrence, receiver, endpoint, firing) DO NOTHING
        ",
    )
    .bind(&notification.occurrence)
    .bind(notification.firing)
    .bind(Json(notification))
    .bind(UnixNanos::from(notification.through))
    .bind(Json(routes))
    .execute(connection)
    .await?;
    Ok(())
}

impl MonitoringStore {
    // --- [HISTORY]

    pub async fn accepted(&self, alerts: &[AlertIdentity]) -> Result<BTreeSet<AlertIdentity>, StoreError> {
        let query =
            sqlx::query_scalar::<_, Json<AlertIdentity>>("SELECT value FROM json_each(?) WHERE EXISTS (SELECT 1 FROM monitoring_delivery WHERE identity = value AND firing AND accepted IS NOT NULL)");
        Ok(query.bind(Json(alerts)).fetch_all(&self.database.reader().await?).await?.into_iter().map(|Json(alert)| alert).collect())
    }

    pub async fn deliveries(&self, occurrences: &[Occurrence]) -> Result<Vec<DeliveryStatus>, StoreError> {
        self.status(None, &occurrences.iter().map(|held| held.id.as_str()).collect::<Vec<_>>()).await
    }

    pub async fn delivery_status(&self, definition: &str, id: Option<&str>) -> Result<Vec<DeliveryStatus>, StoreError> { self.status(Some(definition), id.as_slice()).await }

    async fn status(&self, definition: Option<&str>, occurrences: &[&str]) -> Result<Vec<DeliveryStatus>, StoreError> {
        let rows = sqlx::query(
            "
            SELECT occurrence, delivery, receiver, endpoint, firing, attempts, completed_parts, uncertain_part, accepted, provider, refused, suppressed, failure,
                   accepted IS NULL AND (lease IS NOT NULL OR uncertain OR uncertain_part IS NOT NULL OR EXISTS (
                       SELECT 1 FROM monitoring_attempt WHERE sequence = monitoring_delivery.sequence AND uncertain AND completed_parts = monitoring_delivery.completed_parts
                   )) AS uncertain,
                   CASE WHEN pending THEN max(available, coalesce(lease, available)) END AS retry_at
            FROM monitoring_delivery WHERE occurrence IN (
                SELECT value FROM json_each(?2)
                UNION ALL SELECT occurrence FROM monitoring_occurrence WHERE ?1 IS NOT NULL AND json_array_length(?2) = 0
            ) AND (?1 IS NULL OR definition = ?1 OR substr(definition, 1, length(?1) + 1) = ?1 || '/')
            ORDER BY sequence
            ",
        );
        Ok(rows
            .bind(definition)
            .bind(Json(occurrences))
            .try_map(|row: SqliteRow| {
                let time = |field: &str| row.try_get::<Option<UnixNanos>, _>(field).map(|at| at.map(Timestamp::from));
                Ok(DeliveryStatus {
                    occurrence: row.try_get("occurrence")?,
                    delivery: row.try_get("delivery")?,
                    receiver: row.try_get("receiver")?,
                    endpoint_id: row.try_get("endpoint")?,
                    firing: row.try_get("firing")?,
                    attempts: row.try_get("attempts")?,
                    completed_parts: row.try_get("completed_parts")?,
                    uncertain_part: row.try_get("uncertain_part")?,
                    uncertain: row.try_get("uncertain")?,
                    accepted: time("accepted")?,
                    provider: row.try_get("provider")?,
                    refused: time("refused")?,
                    suppressed: time("suppressed")?,
                    retry_at: time("retry_at")?,
                    failure: row.try_get("failure")?,
                })
            })
            .fetch_all(&self.database.reader().await?)
            .await?)
    }

    pub async fn attempts(&self, delivery: &str) -> Result<Vec<DeliveryAttempt>, StoreError> {
        let query = sqlx::query(
            "SELECT started, finished, completed_parts, uncertain_part, resent_part, provider, failure, uncertain, retry_at FROM monitoring_attempt
             WHERE sequence = (SELECT sequence FROM monitoring_delivery WHERE delivery = ?) ORDER BY attempt",
        );
        Ok(query
            .bind(delivery)
            .try_map(|row: SqliteRow| {
                Ok(DeliveryAttempt {
                    started: row.try_get::<UnixNanos, _>("started")?.into(),
                    finished: row.try_get::<Option<UnixNanos>, _>("finished")?.map(Timestamp::from),
                    completed_parts: row.try_get("completed_parts")?,
                    uncertain_part: row.try_get("uncertain_part")?,
                    resent_part: row.try_get("resent_part")?,
                    provider: row.try_get("provider")?,
                    failure: row.try_get("failure")?,
                    uncertain: row.try_get("uncertain")?,
                    retry_at: row.try_get::<Option<UnixNanos>, _>("retry_at")?.map(Timestamp::from),
                })
            })
            .fetch_all(&self.database.reader().await?)
            .await?)
    }

    // --- [DELIVERY]

    pub async fn deliver_to(&self, definition: &str, destinations: &[Destination<'_>], now: Timestamp) -> Result<DeliveryReport, StoreError> {
        let started = Instant::now();
        let attempts = destinations.iter().rev().unique_by(|held| held.name).map(|held| self.deliver_pending(definition, held, now, started));
        let reports = join_all(attempts).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(DeliveryReport { accepted: reports.iter().map(|held| held.accepted).sum(), failures: reports.into_iter().flat_map(|held| held.failures).collect() })
    }

    async fn deliver_pending(&self, definition: &str, destination: &Destination<'_>, ready_at: Timestamp, started: Instant) -> Result<DeliveryReport, StoreError> {
        let Destination { name, receiver, limit, on_slack_retry, .. } = destination;
        let slack = receiver.is_slack();
        let now = || ready_at.saturating_add(started.elapsed()).unwrap_or(Timestamp::MAX);
        let lease_until = |at: Timestamp| at.saturating_add(receiver.timeout.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX);
        let mut report = DeliveryReport::default();
        let writer = self.database.writer().await?;
        let claim = "
            WITH eligible AS (
                SELECT delivery.sequence, delivery.available, recovered IS NOT NULL OR acknowledged IS NOT NULL AS closed,
                    EXISTS (SELECT 1 FROM monitoring_firing_suppression AS muted WHERE muted.sequence = delivery.sequence
                            AND (began IS NULL OR began <= ?3) AND (ended IS NULL OR ended > ?3)) AS muted,
                    NOT delivery.firing AND EXISTS (
                        SELECT 1 FROM monitoring_delivery AS firing WHERE firing.occurrence = delivery.occurrence AND firing.receiver = ?2
                            AND firing.endpoint = ?6 AND firing.firing AND firing.accepted IS NULL AND NOT firing.pending
                            AND firing.completed_parts = 0 AND firing.uncertain_part IS NULL
                            AND NOT EXISTS (SELECT 1 FROM monitoring_attempt WHERE sequence = firing.sequence AND uncertain)
                    ) AS unheard
                FROM monitoring_delivery AS delivery JOIN monitoring_occurrence USING (occurrence)
                WHERE delivery.receiver = ?2 AND delivery.endpoint = ?6 AND (delivery.definition = ?1 OR substr(delivery.definition, 1, length(?1) + 1) = ?1 || '/')
                    AND delivery.pending AND (delivery.lease IS NULL OR delivery.lease <= ?3)
                    AND NOT EXISTS (
                        SELECT 1 FROM monitoring_delivery AS previous
                        WHERE previous.receiver = ?2 AND previous.endpoint = ?6 AND previous.identity = delivery.identity AND previous.sequence < delivery.sequence
                            AND previous.pending
                    )
            ), candidate AS MATERIALIZED (
                SELECT sequence, muted OR unheard AS discard FROM eligible
                WHERE (closed AND muted) OR unheard OR (
                    available <= ?5 AND NOT muted AND NOT EXISTS (
                        SELECT 1 FROM monitoring_delivery WHERE receiver = ?2 AND endpoint = ?6
                            AND pending AND throttled AND available > ?3
                    )
                )
                ORDER BY available, sequence LIMIT 1
            )
            UPDATE monitoring_delivery
            SET uncertain = uncertain OR lease IS NOT NULL OR uncertain_part IS NOT NULL, updated = ?3,
                uncertain_part = CASE WHEN ?7 AND NOT (SELECT discard FROM candidate) THEN completed_parts + 1 ELSE uncertain_part END,
                attempts = attempts + (SELECT NOT discard FROM candidate),
                lease = CASE WHEN NOT (SELECT discard FROM candidate) THEN ?4 END,
                suppressed = CASE WHEN (SELECT discard FROM candidate) THEN ?3 END
            WHERE sequence = (SELECT sequence FROM candidate)
            RETURNING sequence, attempts, completed_parts, CASE WHEN uncertain THEN uncertain_part END, CASE WHEN lease IS NOT NULL THEN notification END
        ";
        let next_part = "
            WITH suppression AS MATERIALIZED (
                SELECT max(ended IS NULL) AS permanent FROM monitoring_firing_suppression
                WHERE sequence = ?1 AND (began IS NULL OR began <= ?4) AND (ended IS NULL OR ended > ?4)
            )
            UPDATE monitoring_delivery
            SET completed_parts = ?3, updated = ?4, failure = NULL, uncertain = FALSE,
                uncertain_part = CASE WHEN permanent IS NULL THEN ?3 + 1 WHEN completed_parts = ?3 THEN uncertain_part END,
                lease = CASE WHEN permanent IS NULL THEN ?5 END,
                suppressed = CASE WHEN permanent THEN ?4 END
            FROM suppression
            WHERE sequence = ?1 AND attempts = ?2 AND pending AND lease IS NOT NULL AND delivery = ?6
            RETURNING lease
        ";
        let complete = "
            UPDATE monitoring_delivery
            SET updated = ?3, accepted = CASE WHEN ?4 IS NOT NULL THEN ?3 END, provider = ?4, available = ?5, failure = ?6,
                lease = NULL, uncertain = ?7, throttled = ?8, refused = CASE WHEN ?9 THEN ?3 END, completed_parts = ?10, uncertain_part = ?11
            WHERE delivery = ?1 AND attempts = ?2 AND pending AND lease IS NOT NULL
        ";
        for _ in (0..limit.get()).take_while(|attempt| *attempt == 0 || started.elapsed() < receiver.timeout) {
            let began = now();
            let lease = lease_until(began);
            let mut transaction = writer.begin().await?;
            let next = sqlx::query_as::<_, (i64, u32, u32, Option<u32>, Option<Json<Notification>>)>(claim)
                .bind(definition)
                .bind(*name)
                .bind(UnixNanos::from(began))
                .bind(UnixNanos::from(lease))
                .bind(UnixNanos::from(ready_at))
                .bind(&receiver.endpoint)
                .bind(slack)
                .fetch_optional(&mut *transaction)
                .await?;
            transaction.commit().await?;
            let (sequence, attempts, previous, resent, notification) = match next {
                None => break,
                Some((.., None)) => continue,
                Some((sequence, attempts, completed, resent, Some(Json(notification)))) => (sequence, attempts, completed, resent, notification),
            };
            let advance = async |parts: u32, until: Timestamp| -> Result<bool, StoreError> {
                let mut checkpoint = writer.begin().await?;
                let active_lease = sqlx::query_scalar::<_, Option<UnixNanos>>(next_part)
                    .bind(sequence)
                    .bind(attempts)
                    .bind(parts)
                    .bind(UnixNanos::from(now()))
                    .bind(UnixNanos::from(until))
                    .bind(&notification.delivery)
                    .fetch_optional(&mut *checkpoint)
                    .await?
                    .ok_or(StoreError::Displaced { sequence })?;
                checkpoint.commit().await?;
                Ok(active_lease.is_some())
            };
            let lease = match resent {
                Some(part) => {
                    let warn = on_slack_retry.unwrap_or(&SlackRetry::warn);
                    warn(SlackRetry { receiver: (*name).to_owned(), delivery: notification.delivery.clone(), occurrence: notification.occurrence.clone(), part });
                    let renewed = lease_until(now());
                    if !advance(previous, renewed).await? {
                        continue;
                    }
                    renewed
                }
                None => lease,
            };
            let mut progress = SlackProgress { completed: previous, dispatched: None };
            let result = receiver.resume(&notification, &mut progress, async |parts| advance(parts, lease).await).await;
            let SlackProgress { completed, dispatched } = progress;
            let failed = |source, retry_at, completed_parts, uncertain_part| DeliveryFailure {
                alert: notification.alert,
                occurrence: notification.occurrence,
                receiver: (*name).to_owned(),
                completed_parts,
                uncertain_part,
                retry_at,
                source,
            };
            let result = match result {
                Err(source @ DeliveryError::Record { source: StoreError::Displaced { .. }, .. }) => {
                    report.failures.push(failed(source, None, completed, None));
                    break;
                }
                Ok(ControlFlow::Break(_)) => continue,
                Ok(ControlFlow::Continue(receipt)) => Ok(receipt),
                Err(source) => Err(source),
            };
            let pending = dispatched.filter(|&part| part > completed);
            let finished = now();
            let failure = result.as_ref().err();
            let uncertain = failure.is_some_and(DeliveryError::uncertain) && (!slack || pending.is_some());
            let uncertain_part = pending.filter(|_| uncertain).or_else(|| resent.filter(|&part| part > completed));
            let retry_after = failure.and_then(DeliveryError::retry_after);
            let retry = match completed {
                parts if parts > previous => Duration::from_secs(1),
                _ => Duration::from_secs(1 << attempts.saturating_sub(1).min(12)),
            };
            let available = finished.saturating_add(retry_after.unwrap_or_default().max(retry)).unwrap_or(Timestamp::MAX);
            let refused = failure.is_some_and(DeliveryError::permanent);
            let throttled = !refused && (retry_after.is_some() || matches!(failure, Some(DeliveryError::Http { status: StatusCode::TOO_MANY_REQUESTS, .. })));
            let saved = sqlx::query(complete)
                .bind(&notification.delivery)
                .bind(attempts)
                .bind(UnixNanos::from(finished))
                .bind(result.as_ref().ok())
                .bind(UnixNanos::from(available))
                .bind(failure.map(ToString::to_string))
                .bind(uncertain)
                .bind(throttled)
                .bind(refused)
                .bind(completed)
                .bind(uncertain_part)
                .execute(writer)
                .await
                .map_err(StoreError::from)
                .and_then(|saved| (saved.rows_affected() != 0).ok_or(StoreError::Displaced { sequence }));
            match (saved, result) {
                (Err(error), outcome) => {
                    let (retry_at, confirmed, unknown) = match &error {
                        StoreError::Displaced { .. } => (None, completed, uncertain_part),
                        _ => (Some(lease), dispatched.map_or(completed, |part| part - 1), dispatched),
                    };
                    let source = match outcome {
                        Err(source @ DeliveryError::Record { .. }) => source,
                        outcome => DeliveryError::Record { outcome: outcome.map_err(Box::new), source: error },
                    };
                    report.failures.push(failed(source, retry_at, confirmed, unknown));
                    break;
                }
                (Ok(()), Ok(_)) => report.accepted += 1,
                (Ok(()), Err(source)) => report.failures.push(failed(source, (!refused).then_some(available), completed, uncertain_part)),
            }
            if throttled {
                break;
            }
        }
        Ok(report)
    }
}
