use core::cmp::max_by_key;
use core::{fmt, iter, num::NonZero, slice, time::Duration};
use std::collections::BTreeSet;

use futures::future::join_all;
use futures::stream::{self, Stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx_sqlite::SqliteExecutor;
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::AlertIdentity;
use super::occurrences::Occurrence;
use super::receivers::{DeliveryError, Notice, Notification, Receipt, Receiver};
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

    pub(super) fn owed(&self) -> Option<&Delivery> { self.deliveries().find(|delivery| delivery.notice.is_some()) }

    pub(super) fn owed_mut(&mut self) -> Option<&mut Delivery> { iter::once(&mut self.firing).chain(&mut self.recovery).find(|delivery| delivery.notice.is_some()) }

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
    pub outcome: Option<String> = None,
    pub notice: Option<Notice>,
    pub attempts: u32 = 0,
    pub completed_parts: u32 = 0,
    pub in_doubt: bool = false,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum DeliveryState {
    Pending,
    #[display("sending until")]
    Sending,
    #[display("refused, offered again")]
    Refused,
    Suppressed,
    Accepted,
}

impl fmt::Display for Delivery {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {}", self.state, self.at)?;
        self.outcome.iter().try_for_each(|outcome| write!(out, "  {outcome}"))?;
        write!(out, "{}", self.progress())
    }
}

// --- [REPORTS]

#[derive(Debug, Default)]
pub struct DeliveryReport {
    pub accepted: u64,
    pub resent: Vec<Resend>,
    pub failures: Vec<DeliveryFailure>,
}

impl DeliveryReport {
    fn join(self, other: Self) -> Self {
        Self { accepted: self.accepted + other.accepted, resent: iter::chain(self.resent, other.resent).collect(), failures: iter::chain(self.failures, other.failures).collect() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("`{receiver}` may have had part {part} of delivery {delivery} for occurrence {occurrence} before. Sending it again may have caused a duplicate.")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Resend {
    pub receiver: String,
    pub delivery: Uuid,
    pub occurrence: Uuid,
    pub part: u32,
}

#[derive(Debug, thiserror::Error)]
#[error("deliver alert `{}` to `{receiver}` · {source}{}{}", alert.rule, delivery.progress(), self.retry_at().map_or_default(|at| format!(" · retry at {at}")))]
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
        (self.delivery.notice.is_some() && !is_displaced).then_some(self.delivery.at)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROGRESS]

impl Delivery {
    pub const fn part(&self) -> u32 { self.completed_parts + 1 }

    pub(super) const fn is_heard(&self) -> bool { self.completed_parts > 0 || self.in_doubt }

    fn progress(&self) -> impl fmt::Display {
        fmt::from_fn(|out| {
            let completed = NonZero::new(self.completed_parts).filter(|_| self.state != DeliveryState::Accepted);
            completed.iter().try_for_each(|part| write!(out, " · confirmed through part {part}"))?;
            self.in_doubt.then(|| self.part()).iter().try_for_each(|part| write!(out, " · part {part} may have arrived, and a retry sends it again"))
        })
    }

    // --- [TRANSITIONS]

    fn settled(&self, outcome: &Result<Receipt, DeliveryError>, was_in_doubt: bool, now: Timestamp) -> Self {
        let backoff = |error: &DeliveryError| {
            let failed = self.attempts.saturating_sub(self.part());
            Duration::from_secs(1_u64.checked_shl(failed).unwrap_or(u64::MAX)).min(Duration::from_mins(5)).max(error.retry_after().unwrap_or_default())
        };
        let (state, wait) = match outcome {
            Ok(Receipt { is_last: true, .. }) => (DeliveryState::Accepted, Duration::ZERO),
            Ok(Receipt { is_last: false, .. }) => (DeliveryState::Pending, Duration::ZERO),
            Err(error) if error.is_refusal() => (DeliveryState::Refused, Duration::from_mins(15)),
            Err(error) => (DeliveryState::Pending, backoff(error)),
        };
        Self {
            state,
            at: now.saturating_add(wait).unwrap_or(Timestamp::MAX),
            outcome: Some(outcome.as_ref().map_or_else(ToString::to_string, |receipt| receipt.text.clone())),
            notice: self.notice.clone().filter(|_| state != DeliveryState::Accepted),
            completed_parts: self.completed_parts + u32::from(outcome.is_ok()),
            in_doubt: outcome.as_ref().is_err_and(|error| was_in_doubt || error.leaves_doubt()),
            ..*self
        }
    }

    pub(super) fn suppressed(self, at: Timestamp) -> Self { if self.notice.is_some() { Self { state: DeliveryState::Suppressed, at, notice: None, ..self } } else { self } }

    fn merged(self, other: Self) -> Self {
        let completed_parts = self.completed_parts.max(other.completed_parts);
        let in_doubt = [&self, &other].iter().any(|delivery| delivery.in_doubt && delivery.completed_parts == completed_parts);
        let further = max_by_key(self, other, |delivery| (delivery.state.max(DeliveryState::Refused), delivery.completed_parts, delivery.in_doubt, delivery.attempts, delivery.at));
        Self { completed_parts, in_doubt, ..further }
    }
}

// --- [DISPATCH]

struct Claim {
    delivery: Delivery,
    was_in_doubt: bool,
    notification: Notification,
}

struct Sender<'pass> {
    store: &'pass MonitoringStore,
    definition: &'pass str,
    receiver: &'pass Receiver,
    since: Timestamp,
    started: Instant,
}

impl Sender<'_> {
    fn now(&self) -> Timestamp { self.since.saturating_add(self.started.elapsed()).unwrap_or(Timestamp::MAX) }

    async fn deliver(self) -> Result<DeliveryReport, StoreError> {
        let mut report = DeliveryReport::default();
        let (mut is_recorded, mut paused) = (true, Duration::ZERO);
        while is_recorded
            && self.started.elapsed().saturating_sub(paused) < self.receiver.timeout
            && let Some(claim) = self.claim().await?
        {
            let Claim { delivery: claimed, was_in_doubt, notification } = &claim;
            let resend = || Resend { receiver: self.receiver.name.clone(), delivery: claimed.id, occurrence: notification.occurrence, part: claimed.part() };
            report.resent.extend((*was_in_doubt && !self.receiver.deduplicates()).then(resend));
            let outcome = self.receiver.send(notification, claimed.completed_parts).await;
            let settled = self.settle(&claim, &outcome).await;
            is_recorded = matches!(settled, Ok(Some(_)));
            let Claim { delivery: claimed, notification: Notification { alert, occurrence, .. }, .. } = claim;
            let (delivery, outcome) = match settled {
                Ok(Some(delivery)) => (delivery, outcome),
                unrecorded => (claimed, Err(DeliveryError::Unrecorded { outcome: outcome.map(|receipt| receipt.text).map_err(Box::new), source: unrecorded.err() })),
            };
            match outcome {
                Ok(Receipt { is_last, .. }) => {
                    report.accepted += u64::from(is_last);
                    sleep(self.receiver.pause()).await;
                    paused += self.receiver.pause();
                }
                Err(source) => report.failures.push(DeliveryFailure { alert, occurrence, receiver: self.receiver.name.clone(), delivery, source }),
            }
        }
        Ok(report)
    }

    async fn claim(&self) -> Result<Option<Claim>, StoreError> {
        let Receiver { id: receiver, timeout, .. } = self.receiver;
        let mut transaction = self.store.begin().await?;
        let now = self.now();
        let Some(occurrence) = due(&mut *transaction, receiver, self.definition, now).await? else { return Ok(None) };
        let claim = occurrence.recipients.get(receiver).and_then(|recipient| {
            let delivery = recipient.owed()?;
            let lease = now.saturating_add(timeout.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX);
            let claimed = Delivery { state: DeliveryState::Sending, at: lease, attempts: delivery.attempts.saturating_add(1), in_doubt: true, ..delivery.clone() };
            Some(Claim { delivery: claimed, was_in_doubt: delivery.in_doubt, notification: occurrence.notification(recipient)? })
        });
        let claimed = claim.as_ref().and_then(|claim| occurrence.revised(receiver, |_| Some(claim.delivery.clone())));
        self.store.save(&mut transaction, claimed, now).await?;
        transaction.commit().await?;
        Ok(claim)
    }

    async fn settle(&self, Claim { delivery: claimed, was_in_doubt, notification }: &Claim, outcome: &Result<Receipt, DeliveryError>) -> Result<Option<Delivery>, StoreError> {
        let receiver = &self.receiver.id;
        let mut transaction = self.store.begin().await?;
        let now = self.now();
        if let Some(wait) = outcome.as_ref().err().and_then(DeliveryError::retry_after) {
            let throttle = sqlx::query("INSERT OR REPLACE INTO monitoring_throttle (receiver, until) VALUES (?, ?)");
            throttle.bind(receiver.to_string()).bind(UnixNanos::from(now.saturating_add(wait).unwrap_or(Timestamp::MAX))).execute(&mut *transaction).await?;
        }
        let stored = sqlx::query_scalar::<_, Json<Occurrence>>("SELECT record FROM monitoring_occurrence WHERE occurrence = ?");
        let stored = stored.bind(notification.occurrence.to_string()).fetch_optional(&mut *transaction).await?;
        let is_own = |delivery: &Delivery| (delivery.id, delivery.attempts, delivery.state) == (claimed.id, claimed.attempts, DeliveryState::Sending);
        let settled = stored.and_then(|Json(occurrence)| occurrence.revised(receiver, |delivery| is_own(delivery).then(|| delivery.settled(outcome, *was_in_doubt, now))));
        let settled = self.store.save(&mut transaction, settled, now).await?.pop();
        transaction.commit().await?;
        Ok(settled.and_then(|occurrence| occurrence.recipients.get(receiver)?.deliveries().find(|delivery| delivery.id == claimed.id).cloned()))
    }
}

impl MonitoringStore {
    pub async fn deliver_to(&self, definition: &str, receivers: &[Receiver], now: Timestamp) -> Result<DeliveryReport, StoreError> {
        let started = Instant::now();
        let passes = receivers.iter().map(|receiver| Sender { store: self, definition, receiver, since: now, started }.deliver());
        let reports = join_all(passes).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(reports.into_iter().reduce(DeliveryReport::join).unwrap_or_default())
    }

    pub fn deliver_when_due(&self, definition: &str, receiver: &Receiver) -> impl Stream<Item = Result<DeliveryReport, StoreError>> {
        const RESOLUTION: Duration = Duration::from_secs(1);
        stream::unfold(Duration::ZERO, async move |pause| {
            sleep(pause).await;
            let delivering = async {
                while due(&self.database.reader().await?, &receiver.id, definition, Timestamp::now()).await?.is_none() {
                    sleep(RESOLUTION).await;
                }
                self.deliver_to(definition, slice::from_ref(receiver), Timestamp::now()).await
            };
            let report = delivering.await;
            let pause = if report.is_ok() { Duration::ZERO } else { 60 * RESOLUTION };
            Some((report, pause))
        })
    }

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
}

async fn due(connection: impl SqliteExecutor<'_>, receiver: &Uuid, definition: &str, now: Timestamp) -> Result<Option<Occurrence>, StoreError> {
    let due = sqlx::query_scalar::<_, Json<Occurrence>>(
        "
        SELECT alert.record FROM monitoring_queue AS next JOIN monitoring_occurrence AS alert USING (occurrence)
        WHERE next.receiver = ?1 AND next.due <= ?2 AND substr(alert.definition || '/', 1, length(?3) + 1) = ?3 || '/'
            AND NOT EXISTS (SELECT 1 FROM monitoring_throttle WHERE receiver = ?1 AND until > ?2)
            AND NOT EXISTS (
                SELECT 1 FROM monitoring_queue AS earlier JOIN monitoring_occurrence AS former USING (occurrence)
                WHERE earlier.receiver = ?1 AND (former.definition, former.rule, former.subject) = (alert.definition, alert.rule, alert.subject)
                    AND (former.opened, former.occurrence) < (alert.opened, alert.occurrence)
            )
        ORDER BY next.due, alert.through LIMIT 1
        ",
    );
    Ok(due.bind(receiver.to_string()).bind(UnixNanos::from(now)).bind(definition).fetch_optional(connection).await?.map(|Json(occurrence)| occurrence))
}
