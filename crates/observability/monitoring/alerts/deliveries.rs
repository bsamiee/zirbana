use core::cmp::max_by_key;
use core::{fmt, iter, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::stream::{self, Stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx_sqlite::{SqliteConnection, SqliteExecutor};
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::AlertIdentity;
use super::occurrences::{Occurrence, named, revise};
use super::receivers::{DeliveryError, Notification, Receiver};
use crate::storage::{MonitoringStore, contents};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Recipient {
    pub receiver: String,
    pub firing: Delivery,
    pub recovery: Option<Delivery>,
}

impl Recipient {
    pub fn deliveries(&self) -> impl Iterator<Item = &Delivery> { iter::once(&self.firing).chain(&self.recovery) }

    pub(super) fn merged(self, other: Self) -> Self { Self { firing: self.firing.merged(other.firing), recovery: self.recovery.into_iter().chain(other.recovery).reduce(Delivery::merged), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Delivery {
    #[serde(rename = "delivery")]
    pub id: Uuid,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub queued: Timestamp,
    pub state: DeliveryState = DeliveryState::Pending,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub at: Timestamp,
    pub attempts: u32 = 0,
    pub in_doubt: bool = false,
    pub withheld: Option<Withheld> = None,
    pub outcome: Option<String> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DeliveryState {
    #[display("sending until")]
    Sending,
    #[display("throttled until")]
    Throttled,
    Pending,
    #[display("refused, offered again")]
    Refused,
    Accepted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Withheld {
    #[display("acknowledged")]
    Acknowledged,
    #[display("ended in a silence")]
    Silenced,
    #[display("repeats {_0}")]
    Repeats(Uuid),
    #[display("ended after its refusal")]
    Refused,
}

impl Delivery {
    pub const fn is_owed(&self) -> bool { self.withheld.is_none() && !matches!(self.state, DeliveryState::Accepted) }

    pub(super) const fn is_told(&self) -> bool { self.in_doubt || self.withheld.is_none() }

    pub(super) const fn is_heard(&self) -> bool { self.in_doubt || matches!(self.state, DeliveryState::Accepted) }

    const fn doubt(&self) -> &'static str { if self.in_doubt { " · it may have arrived" } else { "" } }

    fn settled(&self, outcome: &Result<String, DeliveryError>, now: Timestamp) -> Self {
        let backoff = Duration::from_secs(1_u64.checked_shl(self.attempts.saturating_sub(1)).unwrap_or(u64::MAX)).min(Duration::from_mins(5));
        let (state, wait) = match outcome.as_ref().map_err(|error| (error.retry_after(), error.is_refusal())) {
            Ok(_) => (DeliveryState::Accepted, Duration::ZERO),
            Err((Some(asked), _)) => (DeliveryState::Throttled, asked.max(backoff)),
            Err((None, true)) => (DeliveryState::Refused, Duration::from_mins(15)),
            Err((None, false)) => (DeliveryState::Pending, backoff),
        };
        Self {
            state,
            at: now.saturating_add(wait).unwrap_or(Timestamp::MAX),
            in_doubt: outcome.as_ref().is_err_and(|error| self.in_doubt || error.leaves_doubt()),
            outcome: Some(outcome.as_ref().map_or_else(ToString::to_string, String::clone)),
            ..*self
        }
    }

    fn merged(self, other: Self) -> Self {
        let in_doubt = self.in_doubt || other.in_doubt;
        let further = max_by_key(self, other, |delivery| (delivery.state == DeliveryState::Accepted, delivery.attempts, delivery.state, delivery.at));
        Self { in_doubt: in_doubt && further.state != DeliveryState::Accepted, ..further }
    }
}

impl fmt::Display for Delivery {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.withheld {
            Some(reason) => write!(out, "withheld, {reason}"),
            None => write!(out, "{} {}", self.state, self.at),
        }?;
        self.outcome.iter().try_for_each(|outcome| write!(out, "  {outcome}"))?;
        out.write_str(self.doubt())
    }
}

// --- [REPORTS]

#[derive(Debug, Default)]
pub struct DeliveryReport {
    pub accepted: u64,
    pub resent: Vec<Resend>,
    pub failures: Vec<DeliveryFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("`{receiver}` may have had delivery {delivery} for occurrence {occurrence} before. Sending it again may have caused a duplicate.")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Resend {
    pub receiver: String,
    pub delivery: Uuid,
    pub occurrence: Uuid,
}

#[derive(Debug, thiserror::Error)]
#[error("deliver alert `{}` to `{receiver}` · {source}{}{}", alert.rule, delivery.doubt(), self.retry_at().map_or_default(|at| format!(" · retry at {at}")))]
pub struct DeliveryFailure {
    pub alert: AlertIdentity,
    pub occurrence: Uuid,
    pub receiver: String,
    pub delivery: Delivery,
    pub source: DeliveryError,
}

impl DeliveryFailure {
    pub fn retry_at(&self) -> Option<Timestamp> {
        let is_displaced = matches!(self.source, DeliveryError::Unrecorded { source: None, .. });
        (self.delivery.is_owed() && !is_displaced).then_some(self.delivery.at)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    // --- [SENDING]

    pub async fn deliver_to(&self, definition: &str, receivers: &[Receiver], now: Timestamp) -> Result<DeliveryReport, StoreError> {
        let reports = join_all(receivers.iter().map(|receiver| self.deliver(definition, receiver, now))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(reports.into_iter().fold(DeliveryReport::default(), |DeliveryReport { accepted, resent, failures }, next| DeliveryReport {
            accepted: accepted + next.accepted,
            resent: iter::chain(resent, next.resent).collect(),
            failures: iter::chain(failures, next.failures).collect(),
        }))
    }

    pub fn deliver_when_due(&self, definition: &str, receiver: &Receiver) -> impl Stream<Item = Result<DeliveryReport, StoreError>> {
        const RESOLUTION: Duration = Duration::from_secs(1);
        stream::unfold(Duration::ZERO, async move |pause| {
            sleep(pause).await;
            let delivering = async {
                while due(&self.database.reader().await?, definition, receiver, Timestamp::now()).await?.is_none() {
                    sleep(RESOLUTION).await;
                }
                self.deliver_to(definition, slice::from_ref(receiver), Timestamp::now()).await
            };
            let report = delivering.await;
            let pause = if report.is_ok() { Duration::ZERO } else { 60 * RESOLUTION };
            Some((report, pause))
        })
    }

    async fn deliver(&self, definition: &str, receiver: &Receiver, since: Timestamp) -> Result<DeliveryReport, StoreError> {
        let started = Instant::now();
        let now = || since.saturating_add(started.elapsed()).unwrap_or(Timestamp::MAX);
        let (mut report, mut sending) = (DeliveryReport::default(), Duration::ZERO);
        while sending < receiver.timeout
            && let Some((claimed, notification)) = self.claim(definition, receiver, now()).await?
        {
            let resend = || Resend { receiver: receiver.name.clone(), delivery: claimed.id, occurrence: notification.occurrence };
            report.resent.extend((claimed.in_doubt && !receiver.deduplicates()).then(resend));
            let sent = Instant::now();
            let outcome = receiver.send(&notification).await;
            sending += sent.elapsed();
            let settled = self.settle(&notification, claimed.attempts, &outcome, now()).await;
            let failed = |delivery, source| DeliveryFailure { alert: notification.alert, occurrence: notification.occurrence, receiver: receiver.name.clone(), delivery, source };
            match (settled, outcome) {
                (Ok(Some(_)), Ok(_)) => {
                    report.accepted += 1;
                    sleep(receiver.pause()).await;
                }
                (Ok(Some(delivery)), Err(source)) => report.failures.push(failed(delivery, source)),
                (unrecorded, outcome) => {
                    report.failures.push(failed(claimed, DeliveryError::Unrecorded { outcome: outcome.map_err(Box::new), source: unrecorded.err() }));
                    break;
                }
            }
        }
        Ok(report)
    }

    async fn claim(&self, definition: &str, receiver: &Receiver, now: Timestamp) -> Result<Option<(Delivery, Notification)>, StoreError> {
        let mut transaction = self.begin().await?;
        let Some(notification) = due(&mut *transaction, definition, receiver, now).await? else { return Ok(None) };
        let until = now.saturating_add(receiver.timeout.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX);
        let claimed = advance(&mut transaction, &notification, |delivery| {
            let in_doubt = delivery.in_doubt || delivery.state == DeliveryState::Sending;
            Some(Delivery { state: DeliveryState::Sending, at: until, attempts: delivery.attempts.saturating_add(1), in_doubt, ..delivery.clone() })
        });
        let claimed = claimed.await?;
        transaction.commit().await?;
        Ok(claimed.map(|delivery| (delivery, notification)))
    }

    async fn settle(&self, notification: &Notification, attempt: u32, outcome: &Result<String, DeliveryError>, now: Timestamp) -> Result<Option<Delivery>, StoreError> {
        let mut transaction = self.begin().await?;
        let is_own = |delivery: &Delivery| (delivery.state, delivery.attempts) == (DeliveryState::Sending, attempt);
        let settled = advance(&mut transaction, notification, |delivery| is_own(delivery).then(|| delivery.settled(outcome, now))).await?;
        transaction.commit().await?;
        Ok(settled)
    }

    // --- [ACCEPTANCE]

    pub async fn accepted(&self, alerts: &[AlertIdentity]) -> Result<BTreeSet<AlertIdentity>, StoreError> {
        let accepted = sqlx::query_scalar(
            "
            SELECT value FROM json_each(?1) AS asked WHERE EXISTS (
                SELECT 1 FROM monitoring_occurrence AS alert CROSS JOIN json_each(alert.record, '$.recipients') AS recipient
                WHERE (definition, rule, subject) = (asked.value ->> 'definition', asked.value ->> 'rule', asked.value -> 'subject') AND recipient.value ->> '$.firing.state' = 'accepted'
            )
            ",
        );
        Ok(contents(accepted.bind(Json(alerts)).fetch_all(&self.database.reader().await?).await?).into_iter().collect())
    }

    pub async fn unaccepted(&self, receivers: &[Receiver], within: Duration, now: Timestamp) -> Result<Vec<Occurrence>, StoreError> {
        let latest = |receiver: &Receiver| UnixNanos::from(now.saturating_sub(within.saturating_add(receiver.delay)).unwrap_or(Timestamp::MIN));
        let unaccepted = sqlx::query_scalar(
            "
            SELECT record FROM monitoring_occurrence
            WHERE occurrence IN (SELECT occurrence FROM monitoring_queue JOIN json_each(?1) AS asked ON receiver = asked.key AND permitted <= asked.value - hold)
                AND record ->> '$.acknowledged' IS NULL AND NOT EXISTS (SELECT 1 FROM json_each(record, '$.recipients') WHERE 'accepted' IN (value ->> '$.firing.state', value ->> '$.recovery.state'))
            ORDER BY opened, occurrence
            ",
        );
        let asked = receivers.iter().map(|receiver| (receiver.id, latest(receiver))).collect::<BTreeMap<_, _>>();
        Ok(contents(unaccepted.bind(Json(asked)).fetch_all(&self.database.reader().await?).await?))
    }
}

async fn due(connection: impl SqliteExecutor<'_>, definition: &str, receiver: &Receiver, now: Timestamp) -> Result<Option<Notification>, StoreError> {
    let due = sqlx::query_scalar::<_, Json<Notification>>(
        "
        SELECT next.notification FROM monitoring_queue AS next JOIN monitoring_occurrence AS alert USING (occurrence)
        WHERE next.receiver = ?1 AND next.due <= ?2 - next.hold AND substr(alert.definition || '/', 1, length(?3) + 1) = ?3 || '/'
            AND NOT EXISTS (SELECT 1 FROM monitoring_throttle WHERE receiver = ?1 AND until > ?2 - next.hold)
            AND NOT EXISTS (
                SELECT 1 FROM monitoring_queue AS earlier JOIN monitoring_occurrence AS former USING (occurrence)
                WHERE earlier.receiver = ?1 AND (former.definition, former.rule, former.subject) = (alert.definition, alert.rule, alert.subject)
                    AND (former.opened, former.occurrence) < (alert.opened, alert.occurrence)
            )
        ORDER BY next.due, alert.through LIMIT 1
        ",
    );
    let due = due.bind(receiver.id.to_string()).bind(UnixNanos::from(now.saturating_sub(receiver.delay).unwrap_or(Timestamp::MIN))).bind(definition);
    Ok(due.fetch_optional(connection).await?.map(|Json(notification)| notification))
}

async fn advance(
    connection: &mut SqliteConnection,
    &Notification { occurrence, delivery, .. }: &Notification,
    next: impl FnOnce(&Delivery) -> Option<Delivery>,
) -> Result<Option<Delivery>, StoreError> {
    let advanced = revise(&mut *connection, named(occurrence), Duration::ZERO, |stored| {
        let mut alert = stored.into_iter().next()?;
        let current = alert.recipients.values_mut().flat_map(|recipient| iter::once(&mut recipient.firing).chain(&mut recipient.recovery)).find(|current| current.id == delivery)?;
        *current = next(current)?;
        Some(alert)
    });
    let advanced = advanced.await?;
    hold_back(connection, &advanced).await?;
    Ok(advanced.iter().flat_map(Occurrence::deliveries).find(|current| current.id == delivery).cloned())
}

pub(super) async fn hold_back(connection: &mut SqliteConnection, alerts: &[Occurrence]) -> Result<(), StoreError> {
    let deliveries = alerts.iter().flat_map(|alert| &alert.recipients).flat_map(|(receiver, recipient)| recipient.deliveries().map(move |delivery| (receiver, delivery)));
    let throttled = deliveries.filter(|(_, delivery)| delivery.state == DeliveryState::Throttled).map(|(receiver, delivery)| (receiver, UnixNanos::from(delivery.at))).into_grouping_map().max();
    let throttle =
        sqlx::query("INSERT INTO monitoring_throttle (receiver, until) SELECT key, value FROM json_each(?) WHERE TRUE ON CONFLICT (receiver) DO UPDATE SET until = max(until, excluded.until)");
    throttle.bind(Json(throttled)).execute(connection).await?;
    Ok(())
}
