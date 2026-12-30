use core::{iter, slice, time::Duration};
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
use super::deliveries::{Delivery, DeliveryState};
use super::occurrences::{Attempt, Occurrence, silences};
use super::receivers::{DeliveryError, Receipt, Receiver, Route};
use crate::storage::{MonitoringStore, contents};

// --- [TYPES] ---------------------------------------------------------------------------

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
#[error("deliver alert `{}` to `{receiver}` · {source}{}{}", alert.rule, delivery.progress(), retry_at.map_or_default(|at| format!(" · retry at {at}")))]
pub struct DeliveryFailure {
    pub receiver: String,
    pub alert: AlertIdentity,
    pub occurrence: Uuid,
    pub delivery: Delivery,
    pub retry_at: Option<Timestamp>,
    pub source: DeliveryError,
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

    fn lease(&self) -> Timestamp { self.now().saturating_add(self.receiver.timeout.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX) }

    async fn deliver(self) -> Result<DeliveryReport, StoreError> {
        let mut report = DeliveryReport::default();
        let mut is_recorded = true;
        while is_recorded
            && self.started.elapsed() < self.receiver.timeout
            && let Some(attempt) = self.claim().await?
        {
            let Attempt { former, notification } = &attempt;
            let resend = || Resend { receiver: self.receiver.route.receiver.clone(), delivery: former.id, occurrence: notification.occurrence, part: former.part() };
            report.resent.extend((former.in_doubt && !self.receiver.deduplicates()).then(resend));
            let outcome = self.receiver.send(notification, former.completed_parts).await;
            let settled = self.settle(&attempt, &outcome).await;
            is_recorded = matches!(settled, Ok(Some(_)));
            let Attempt { former, notification } = attempt;
            let answered = |outcome: Result<Receipt, DeliveryError>| outcome.map(|receipt| receipt.text).map_err(Box::new);
            let (settled, outcome) = match settled {
                Ok(Some(delivery)) => (delivery, outcome),
                Ok(None) => (former.sending(self.lease(), notification.notice), Err(DeliveryError::Displaced { outcome: answered(outcome) })),
                Err(source) => (former.sending(self.lease(), notification.notice), Err(DeliveryError::Record { outcome: answered(outcome), source })),
            };
            match outcome {
                Ok(Receipt { is_last, .. }) => report.accepted += u64::from(is_last),
                Err(source) => {
                    let receiver = self.receiver.route.receiver.clone();
                    let retry_at = settled.state.notice().filter(|_| !matches!(source, DeliveryError::Displaced { .. })).map(|_| settled.state.at());
                    report.failures.push(DeliveryFailure { receiver, alert: notification.alert, occurrence: notification.occurrence, delivery: settled, retry_at, source });
                }
            }
        }
        Ok(report)
    }

    async fn claim(&self) -> Result<Option<Attempt>, StoreError> {
        loop {
            let mut transaction = self.store.begin().await?;
            let now = self.now();
            let Some(occurrence) = due(&mut *transaction, &self.receiver.route, self.definition, now).await? else { break Ok(None) };
            let elders = sqlx::query_scalar(
                "
                SELECT elder.record FROM monitoring_occurrence AS elder JOIN monitoring_occurrence AS alert ON alert.occurrence = ?
                WHERE elder.open AND (elder.definition, elder.rule, elder.subject) = (alert.definition, alert.rule, alert.subject)
                    AND (elder.opened, elder.occurrence) < (alert.opened, alert.occurrence)
                ",
            );
            let elders = contents::<Occurrence>(elders.bind(occurrence.id.to_string()).fetch_all(&mut *transaction).await?);
            let silences = silences(&mut *transaction).await?;
            let reviewed = occurrence.reviewed(&silences, &elders, now);
            let recipient = reviewed.recipients.iter().find(|recipient| recipient.route == self.receiver.route);
            let recipient = recipient.filter(|recipient| reviewed.due(recipient, &silences, self.store.peer_delay).is_some_and(|due| due <= now));
            let attempt = recipient.and_then(|recipient| reviewed.attempt(recipient));
            let next = match &attempt {
                Some(Attempt { former, notification }) => reviewed.with(&former.sending(self.lease(), notification.notice.clone())),
                None => reviewed,
            };
            self.store.save(&mut transaction, [next], now).await?;
            transaction.commit().await?;
            if attempt.is_some() {
                break Ok(attempt);
            }
        }
    }

    async fn settle(&self, Attempt { former, notification }: &Attempt, outcome: &Result<Receipt, DeliveryError>) -> Result<Option<Delivery>, StoreError> {
        let mut transaction = self.store.begin().await?;
        let now = self.now();
        if let Some(wait) = outcome.as_ref().err().and_then(DeliveryError::retry_after) {
            let Route { receiver, endpoint_id } = &self.receiver.route;
            let throttle = sqlx::query("INSERT OR REPLACE INTO monitoring_throttle (receiver, endpoint, until) VALUES (?, ?, ?)");
            throttle.bind(receiver).bind(endpoint_id).bind(UnixNanos::from(now.saturating_add(wait).unwrap_or(Timestamp::MAX))).execute(&mut *transaction).await?;
        }
        let stored = sqlx::query_scalar::<_, Json<Occurrence>>("SELECT record FROM monitoring_occurrence WHERE occurrence = ?");
        let stored = stored.bind(notification.occurrence.to_string()).fetch_optional(&mut *transaction).await?;
        let is_own = |delivery: &Delivery| delivery.id == former.id && delivery.attempts == former.attempts.saturating_add(1) && matches!(delivery.state, DeliveryState::Sending { .. });
        let claimed = stored.map(|Json(occurrence)| occurrence).filter(|occurrence| occurrence.deliveries().any(is_own));
        let settled = claimed.map(|occurrence| occurrence.with(&former.settled(outcome, notification.notice.clone(), now)));
        let settled = self.store.save(&mut transaction, settled, now).await?.pop();
        transaction.commit().await?;
        Ok(settled.and_then(|occurrence| occurrence.deliveries().find(|delivery| delivery.id == former.id).cloned()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn deliver_to(&self, definition: &str, receivers: &[Receiver], now: Timestamp) -> Result<DeliveryReport, StoreError> {
        let started = Instant::now();
        let passes = receivers.iter().map(|receiver| Sender { store: self, definition, receiver, since: now, started }.deliver());
        let reports = join_all(passes).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(reports.into_iter().reduce(DeliveryReport::join).unwrap_or_default())
    }

    pub fn deliver_when_due(&self, definition: &str, receiver: &Receiver) -> impl Stream<Item = Result<DeliveryReport, StoreError>> {
        const RESOLUTION: Duration = Duration::from_secs(1);
        stream::unfold((self, definition, receiver, Duration::ZERO), async |(store, scope, receiver, pause)| {
            sleep(pause).await;
            let report = loop {
                let waiting = async { due(&store.database.reader().await?, &receiver.route, scope, Timestamp::now()).await };
                match waiting.await {
                    Ok(Some(_)) => break store.deliver_to(scope, slice::from_ref(receiver), Timestamp::now()).await,
                    Ok(None) => sleep(RESOLUTION).await,
                    Err(error) => break Err(error),
                }
            };
            let pause = if report.is_ok() { Duration::ZERO } else { 60 * RESOLUTION };
            Some((report, (store, scope, receiver, pause)))
        })
    }

    pub async fn accepted(&self, alerts: &[AlertIdentity]) -> Result<BTreeSet<AlertIdentity>, StoreError> {
        let accepted = sqlx::query_scalar(
            "
            SELECT value FROM json_each(?1) AS asked WHERE EXISTS (
                SELECT 1 FROM monitoring_occurrence AS alert CROSS JOIN json_each(alert.record, '$.recipients') AS recipient
                WHERE (definition, rule, subject) = (asked.value ->> 'definition', asked.value ->> 'rule', asked.value -> 'subject')
                    AND recipient.value ->> '$.firing.state.kind' = 'accepted'
            )
            ",
        );
        Ok(contents(accepted.bind(Json(alerts)).fetch_all(&self.database.reader().await?).await?).into_iter().collect())
    }
}

async fn due(connection: impl SqliteExecutor<'_>, Route { receiver, endpoint_id }: &Route, definition: &str, now: Timestamp) -> Result<Option<Occurrence>, StoreError> {
    let due = sqlx::query_scalar::<_, Json<Occurrence>>(
        "
        SELECT alert.record FROM monitoring_queue AS next JOIN monitoring_occurrence AS alert USING (occurrence)
        WHERE (next.receiver, next.endpoint) = (?1, ?2) AND next.due <= ?3 AND substr(alert.definition || '/', 1, length(?4) + 1) = ?4 || '/'
            AND NOT EXISTS (SELECT 1 FROM monitoring_throttle WHERE (receiver, endpoint) = (?1, ?2) AND until > ?3)
            AND NOT EXISTS (
                SELECT 1 FROM monitoring_queue AS earlier JOIN monitoring_occurrence AS former USING (occurrence)
                WHERE (earlier.receiver, earlier.endpoint) = (?1, ?2) AND (former.definition, former.rule, former.subject) = (alert.definition, alert.rule, alert.subject)
                    AND (former.opened, former.occurrence) < (alert.opened, alert.occurrence)
            )
        ORDER BY next.due, alert.through LIMIT 1
        ",
    );
    Ok(due.bind(receiver).bind(endpoint_id).bind(UnixNanos::from(now)).bind(definition).fetch_optional(connection).await?.map(|Json(occurrence)| occurrence))
}
