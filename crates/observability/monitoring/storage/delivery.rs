use core::{fmt, num::NonZero, ops::ControlFlow, slice, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use futures::stream::{self, Stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::types::{Json, Text};
use sqlx::{FromRow, Row};
use sqlx_sqlite::{SqlitePool, SqliteRow};
use strum::VariantArray;
use tokio::time::{Instant, sleep};

use super::receiver::{DeliveryError, Disposition, Notification, Receiver};
use super::{MonitoringStore, StoreError, UnixNanos};
use crate::alerts::{AlertIdentity, Severity};

// --- [TYPES] ---------------------------------------------------------------------------

pub struct Destination<'destination> {
    pub name: &'destination str,
    pub receiver: Receiver,
    pub minimum: Severity = Severity::Info,
    pub on_resend: &'destination (dyn Fn(Resend) + Sync) = &Resend::warn,
}

impl fmt::Debug for Destination<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, receiver, minimum, .. } = self;
        out.debug_struct("Destination").field("name", name).field("receiver", receiver).field("minimum", minimum).finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("`{receiver}` may already have part {part} of delivery {delivery} for occurrence {occurrence}. Resending it may cause a duplicate.")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Resend {
    pub receiver: String,
    pub delivery: String,
    pub occurrence: String,
    pub part: u32,
}

impl Resend {
    pub fn warn(self) { tracing::warn!("{self}") }
}

#[derive(Debug, Default)]
pub struct DeliveryReport {
    pub accepted: u64,
    pub failures: Vec<DeliveryFailure>,
}

#[derive(Debug, thiserror::Error)]
#[error("deliver alert `{}` to `{receiver}` · {source}{}{}", alert.rule, progress(*completed_parts, *uncertain_part), retry_at.map_or_default(|at| format!(" · retry at {at}")))]
pub struct DeliveryFailure {
    pub alert: AlertIdentity,
    pub occurrence: String,
    pub receiver: String,
    pub completed_parts: u32,
    pub uncertain_part: Option<u32>,
    pub retry_at: Option<Timestamp>,
    pub source: DeliveryError,
}

// --- [HISTORY]

#[derive(Debug, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct DeliveryStatus {
    pub occurrence: String,
    pub delivery: String,
    pub receiver: String,
    #[sqlx(rename = "endpoint")]
    pub endpoint_id: String,
    pub firing: bool,
    #[sqlx(flatten)]
    pub state: DeliveryState,
    pub attempts: u64,
    pub completed_parts: u32,
    pub uncertain_part: Option<u32>,
    pub failure: Option<String>,
}

impl DeliveryStatus {
    #[must_use]
    pub fn progress(&self) -> impl fmt::Display {
        let completed = match self.state {
            DeliveryState::Accepted { .. } => 0,
            DeliveryState::Pending { .. } | DeliveryState::Refused { .. } | DeliveryState::Suppressed { .. } => self.completed_parts,
        };
        progress(completed, self.uncertain_part)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, strum::EnumDiscriminants)]
#[strum_discriminants(name(Outcome), vis(pub(super)), derive(Serialize, strum::EnumString), serde(rename_all = "lowercase"), strum(serialize_all = "lowercase"))]
#[serde(tag = "kind", rename_all = "camelCase", rename_all_fields = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DeliveryState {
    #[display("pending {retry_at}")]
    Pending {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        retry_at: Timestamp,
    },
    #[display("accepted {at}")]
    Accepted {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
        receipt: String,
    },
    #[display("refused {at}")]
    Refused {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
    },
    #[display("suppressed {at}")]
    Suppressed {
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
    },
}

// --- [SENDING]

#[derive(Serialize)]
pub(super) struct Route<'destination> {
    receiver: &'destination str,
    endpoint: &'destination str,
    severity: Severity,
}

#[derive(FromRow)]
struct Claim {
    sequence: i64,
    pending: bool,
    #[sqlx(rename = "attempts")]
    attempt: u32,
    completed_parts: u32,
    uncertain_part: Option<u32>,
    #[sqlx(try_from = "UnixNanos")]
    available: Timestamp,
    #[sqlx(flatten)]
    notification: Notification,
}

#[derive(Serialize)]
struct Settlement {
    outcome: Outcome,
    completed_parts: u32,
    uncertain_part: Option<u32>,
    available: UnixNanos,
    throttled: bool,
    receipt: Option<String>,
    failure: Option<String>,
}

impl Claim {
    const fn part(&self) -> u32 { self.completed_parts + 1 }

    fn settlement(&self, answer: &Result<ControlFlow<String, String>, DeliveryError>, now: Timestamp) -> Settlement {
        let Self { completed_parts, uncertain_part, available, .. } = *self;
        let unchanged = Settlement { outcome: Outcome::Pending, completed_parts, uncertain_part, available: available.into(), throttled: false, receipt: None, failure: None };
        match answer {
            Ok(progress) => {
                let (outcome, receipt) = match progress {
                    ControlFlow::Continue(receipt) => (Outcome::Pending, receipt),
                    ControlFlow::Break(receipt) => (Outcome::Accepted, receipt),
                };
                Settlement { outcome, completed_parts: self.part(), uncertain_part: None, receipt: Some(receipt.clone()), ..unchanged }
            }
            Err(error) => match error.disposition() {
                Disposition::Refused => Settlement { outcome: Outcome::Refused, failure: Some(error.to_string()), ..unchanged },
                Disposition::Retryable { uncertain, throttle } => {
                    let failed = self.attempt.saturating_sub(self.part()).min(12);
                    let delay = Duration::from_secs(1 << failed).max(throttle.unwrap_or_default());
                    Settlement {
                        uncertain_part: uncertain_part.or_else(|| uncertain.then(|| self.part())),
                        available: now.saturating_add(delay).unwrap_or(Timestamp::MAX).into(),
                        throttled: throttle.is_some(),
                        failure: Some(error.to_string()),
                        ..unchanged
                    }
                }
            },
        }
    }

    fn failure(self, receiver: &str, uncertain_part: Option<u32>, retry_at: Option<Timestamp>, source: DeliveryError) -> DeliveryFailure {
        let Self { completed_parts, notification: Notification { alert, occurrence, .. }, .. } = self;
        DeliveryFailure { alert, occurrence, receiver: receiver.to_owned(), completed_parts, uncertain_part, retry_at, source }
    }
}

struct Sender<'pass> {
    writer: &'pass SqlitePool,
    definition: &'pass str,
    destination: &'pass Destination<'pass>,
    since: Timestamp,
    started: Instant,
}

impl Sender<'_> {
    fn now(&self) -> Timestamp { self.since.saturating_add(self.started.elapsed()).unwrap_or(Timestamp::MAX) }

    fn lease(&self) -> Timestamp { self.now().saturating_add(self.destination.receiver.timeout.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX) }

    async fn deliver(self) -> Result<DeliveryReport, StoreError> {
        let Destination { name, receiver, on_resend, .. } = self.destination;
        let mut report = DeliveryReport::default();
        while self.started.elapsed() < receiver.timeout
            && let Some(claim) = self.claim().await?
        {
            let Notification { delivery, occurrence, .. } = &claim.notification;
            let repeated = claim.uncertain_part.filter(|_| !receiver.deduplicates());
            repeated.into_iter().for_each(|part| on_resend(Resend { receiver: (*name).to_owned(), delivery: delivery.clone(), occurrence: occurrence.clone(), part }));
            if !self.begin(&claim).await? {
                continue;
            }
            let answer = receiver.send(&claim.notification, claim.completed_parts).await;
            let settlement = claim.settlement(&answer, self.now());
            let retry_at = (settlement.outcome == Outcome::Pending).then(|| settlement.available.into());
            let settled = self.settle(&claim, &settlement).await;
            match (answer, settled) {
                (Ok(ControlFlow::Continue(_)), Ok(())) => {}
                (Ok(ControlFlow::Break(_)), Ok(())) => report.accepted += 1,
                (Err(source), Ok(())) => report.failures.push(claim.failure(name, settlement.uncertain_part, retry_at, source)),
                (unrecorded, Err(source)) => {
                    let lease = match source {
                        StoreError::Displaced { .. } => None,
                        _ => Some(self.lease()),
                    };
                    let outcome = unrecorded.map(|(ControlFlow::Continue(receipt) | ControlFlow::Break(receipt))| receipt).map_err(Box::new);
                    let part = claim.part();
                    report.failures.push(claim.failure(name, Some(part), lease, DeliveryError::Record { outcome, source }));
                    break;
                }
            }
        }
        Ok(report)
    }

    async fn claim(&self) -> Result<Option<Claim>, StoreError> {
        let Destination { name, receiver, .. } = self.destination;
        let claim = "
            UPDATE monitoring_delivery SET updated = ?1 ->> 'now', attempts = attempts + (NOT suppressed),
                lease = iif(suppressed, NULL, ?1 ->> 'lease'), outcome = iif(suppressed, 'suppressed', outcome)
            FROM (
                SELECT sequence AS next, suppressed FROM monitoring_queue
                WHERE (receiver, endpoint) = (?1 ->> 'receiver', ?1 ->> 'endpoint') AND due <= ?1 ->> 'now'
                    AND substr(definition || '/', 1, length(?1 ->> 'definition') + 1) = (?1 ->> 'definition') || '/'
                ORDER BY available, sequence LIMIT 1
            )
            WHERE sequence = next
            RETURNING sequence, pending, attempts, completed_parts, uncertain_part, available, delivery, occurrence, definition, rule, subject, severity, firing, since, through, evidence
        ";
        loop {
            let pass = json!({ "receiver": name, "endpoint": receiver.endpoint, "definition": self.definition, "now": UnixNanos::from(self.now()), "lease": UnixNanos::from(self.lease()) });
            match sqlx::query_as(claim).bind(Json(pass)).fetch_optional(self.writer).await? {
                Some(Claim { pending: false, .. }) => {}
                claimed => break Ok(claimed),
            }
        }
    }

    async fn begin(&self, claim: &Claim) -> Result<bool, StoreError> {
        let Notification { delivery, occurrence, firing, .. } = &claim.notification;
        let begin = sqlx::query_scalar(
            "
            UPDATE monitoring_delivery SET updated = ?1 ->> 'now', lease = iif(muted, NULL, ?1 ->> 'lease'), uncertain_part = iif(muted, uncertain_part, completed_parts + 1)
            FROM (SELECT ifnull(max(until) > ?1 ->> 'now', FALSE) AS muted FROM monitoring_mute WHERE ?1 ->> 'firing' AND occurrence = ?1 ->> 'occurrence')
            WHERE (delivery, attempts) = (?1 ->> 'delivery', ?1 ->> 'attempt') AND pending AND lease IS NOT NULL
            RETURNING lease IS NOT NULL
            ",
        );
        let attempt = json!({ "delivery": delivery, "attempt": claim.attempt, "occurrence": occurrence, "firing": firing, "now": UnixNanos::from(self.now()), "lease": UnixNanos::from(self.lease()) });
        begin.bind(Json(attempt)).fetch_optional(self.writer).await?.ok_or(StoreError::Displaced { sequence: claim.sequence })
    }

    async fn settle(&self, claim: &Claim, settlement: &Settlement) -> Result<(), StoreError> {
        let settle = sqlx::query(
            "
            UPDATE monitoring_delivery SET updated = ?3, lease = NULL, outcome = ?4 ->> 'outcome', completed_parts = ?4 ->> 'completed_parts', uncertain_part = ?4 ->> 'uncertain_part',
                available = ?4 ->> 'available', throttled = ?4 ->> 'throttled', receipt = ?4 ->> 'receipt', failure = ?4 ->> 'failure'
            WHERE (delivery, attempts) = (?1, ?2) AND pending AND lease IS NOT NULL
            ",
        );
        let settled = settle.bind(&claim.notification.delivery).bind(claim.attempt).bind(UnixNanos::from(self.now())).bind(Json(settlement)).execute(self.writer).await?;
        (settled.rows_affected() == 1).ok_or(StoreError::Displaced { sequence: claim.sequence })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn deliver_to(&self, definition: &str, destinations: &[Destination<'_>], now: Timestamp) -> Result<DeliveryReport, StoreError> {
        let (writer, started) = (self.database.writer().await?, Instant::now());
        let passes = destinations.iter().map(|destination| Sender { writer, definition, destination, since: now, started }.deliver());
        let reports = join_all(passes).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(DeliveryReport { accepted: reports.iter().map(|report| report.accepted).sum(), failures: reports.into_iter().flat_map(|report| report.failures).collect() })
    }

    pub fn deliver_when_due(&self, definition: &str, destination: &Destination<'_>) -> impl Stream<Item = Result<DeliveryReport, StoreError>> {
        const RESOLUTION: Duration = Duration::from_secs(1);
        stream::unfold((self, definition, destination, Duration::ZERO), async |(store, scope, receiver, pause)| {
            sleep(pause).await;
            let report = loop {
                match store.is_due(scope, receiver).await {
                    Ok(true) => break store.deliver_to(scope, slice::from_ref(receiver), Timestamp::now()).await,
                    Ok(false) => sleep(RESOLUTION).await,
                    Err(error) => break Err(error),
                }
            };
            let pause = if report.is_ok() { Duration::ZERO } else { 60 * RESOLUTION };
            Some((report, (store, scope, receiver, pause)))
        })
    }

    async fn is_due(&self, definition: &str, destination: &Destination<'_>) -> Result<bool, StoreError> {
        let due = sqlx::query_scalar(
            "
            SELECT EXISTS (
                SELECT 1 FROM monitoring_queue WHERE (receiver, endpoint) = (?1, ?2) AND due <= ?3 AND substr(definition || '/', 1, length(?4) + 1) = ?4 || '/'
            )
            ",
        );
        Ok(due.bind(destination.name).bind(&destination.receiver.endpoint).bind(UnixNanos::from(Timestamp::now())).bind(definition).fetch_one(&self.database.reader().await?).await?)
    }

    pub async fn accepted(&self, alerts: &[AlertIdentity]) -> Result<BTreeSet<AlertIdentity>, StoreError> {
        let accepted = sqlx::query_scalar::<_, Json<AlertIdentity>>(
            "
            SELECT value FROM json_each(?1) WHERE EXISTS (
                SELECT 1 FROM monitoring_delivery WHERE (definition, rule, subject) = (value ->> 'definition', value ->> 'rule', value -> 'subject') AND firing AND outcome = 'accepted'
            )
            ",
        );
        Ok(accepted.bind(Json(alerts)).fetch_all(&self.database.reader().await?).await?.into_iter().map(|Json(alert)| alert).collect())
    }
}

pub(super) fn routes<'set>(destinations: &'set [Destination<'set>]) -> Vec<Route<'set>> {
    let routed = destinations.iter().cartesian_product(Severity::VARIANTS).filter(|(destination, severity)| destination.minimum <= **severity);
    routed.map(|(destination, severity)| Route { receiver: destination.name, endpoint: &destination.receiver.endpoint, severity: *severity }).collect()
}

fn progress(completed: u32, uncertain: Option<u32>) -> impl fmt::Display {
    fmt::from_fn(move |out| {
        NonZero::new(completed).map_or(Ok(()), |part| write!(out, " · confirmed through part {part}"))?;
        uncertain.map_or(Ok(()), |part| write!(out, " · part {part} may have arrived, and a retry sends it again"))
    })
}

impl From<Text<Self>> for Severity {
    fn from(Text(severity): Text<Self>) -> Self { severity }
}

impl FromRow<'_, SqliteRow> for DeliveryState {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let time = |column: &str| row.try_get::<UnixNanos, _>(column).map(Timestamp::from);
        let Text(outcome) = row.try_get("outcome")?;
        Ok(match outcome {
            Outcome::Pending => Self::Pending { retry_at: time("retry_at")? },
            Outcome::Accepted => Self::Accepted { at: time("updated")?, receipt: row.try_get("receipt")? },
            Outcome::Refused => Self::Refused { at: time("updated")? },
            Outcome::Suppressed => Self::Suppressed { at: time("updated")? },
        })
    }
}
