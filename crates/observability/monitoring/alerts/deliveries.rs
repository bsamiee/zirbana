use core::cmp::max_by_key;
use core::{fmt, future::ready, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::stream::{self, Stream, TryStreamExt};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx_sqlite::{SqliteConnection, SqliteExecutor};
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::occurrences::{Occurrence, merge, stored};
use super::receivers::{DeliveryError, Notification, Receiver};
use super::{AlertIdentity, Evaluation};
use crate::storage::{MonitoringStore, contents};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Recipient {
    pub receiver: String,
    pub firing: Delivery,
    pub recovery: Option<Delivery>,
}

impl Recipient {
    pub fn deliveries(&self) -> impl Iterator<Item = &Delivery> { iter::once(&self.firing).chain(&self.recovery) }

    pub(super) fn merged(self, other: Self) -> Self { Self { firing: self.firing.merged(other.firing), recovery: self.recovery.into_iter().chain(other.recovery).reduce(Delivery::merged), ..self } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    #[serde(rename = "delivery")]
    pub id: Uuid,
    #[schemars(with = "String")]
    pub queued: Timestamp,
    pub state: DeliveryState = DeliveryState::Pending,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub attempts: u32 = 0,
    pub in_doubt: bool = false,
    pub withheld: Option<Withheld> = None,
    pub outcome: Option<String> = None,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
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

#[derive(Debug, Default)]
pub struct DeliveryReport {
    pub accepted: u64,
    pub resent: Vec<Resend>,
    pub failures: Vec<DeliveryFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("`{receiver}` may have had delivery {delivery} for occurrence {occurrence} before. Sending it again may have caused a duplicate.")]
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
    pub fn retry_at(&self) -> Option<Timestamp> { self.delivery.is_owed().then_some(self.delivery.at) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub fn deliver_when_due(&self, definition: &str, receiver: &Receiver) -> impl Stream<Item = Result<DeliveryReport, StoreError>> {
        const RESOLUTION: Duration = Duration::from_secs(1);
        let reports = stream::unfold(Duration::ZERO, async move |pause| {
            sleep(pause).await;
            let report = self.deliver_to(definition, receiver, Timestamp::now()).await;
            let pause = if report.is_ok() { RESOLUTION } else { 60 * RESOLUTION };
            Some((report, pause))
        });
        reports.try_filter(|DeliveryReport { accepted, failures, .. }| ready(*accepted > 0 || !failures.is_empty()))
    }

    pub async fn deliver_to(&self, definition: &str, receiver: &Receiver, since: Timestamp) -> Result<DeliveryReport, StoreError> {
        let started = Instant::now();
        let now = || since.saturating_add(started.elapsed()).unwrap_or(Timestamp::MAX);
        let (mut report, mut sending) = (DeliveryReport::default(), Duration::ZERO);
        while sending < receiver.timeout
            && let Some((notification, alert, claimed)) = self.claim(definition, receiver, now()).await?
        {
            let resend = || Resend { receiver: receiver.name.clone(), delivery: claimed.id, occurrence: notification.occurrence };
            report.resent.extend((claimed.in_doubt && !receiver.deduplicates()).then(resend));
            let sent = Instant::now();
            let outcome = receiver.send(&notification).await;
            sending += sent.elapsed();
            let settled = self.settle(alert, claimed.settled(&outcome, now())).await;
            let failed = |delivery, source| DeliveryFailure { alert: notification.alert, occurrence: notification.occurrence, receiver: receiver.name.clone(), delivery, source };
            match (settled, outcome) {
                (Ok(_), Ok(_)) => {
                    report.accepted += 1;
                    sleep(receiver.pause).await;
                }
                (Ok(delivery), Err(source)) => report.failures.push(failed(delivery, source)),
                (Err(source), outcome) => {
                    report.failures.push(failed(claimed, DeliveryError::Unrecorded { outcome: outcome.map_err(Box::new), source }));
                    break;
                }
            }
        }
        Ok(report)
    }

    async fn claim(&self, definition: &str, receiver: &Receiver, now: Timestamp) -> Result<Option<(Notification, Occurrence, Delivery)>, StoreError> {
        if due(&self.database.reader().await?, definition, receiver, now).await?.is_none() {
            return Ok(None);
        }
        let mut transaction = self.database.begin().await?;
        let Some(notification) = due(&mut *transaction, definition, receiver, now).await? else { return Ok(None) };
        let Some(alert) = stored(&mut *transaction, notification.occurrence).await? else { return Ok(None) };
        let Some(owed) = alert.deliveries().find(|delivery| delivery.id == notification.delivery).cloned() else { return Ok(None) };
        let until = now.saturating_add(receiver.timeout.saturating_add(Duration::from_secs(5))).unwrap_or(Timestamp::MAX);
        let in_doubt = owed.in_doubt || owed.state == DeliveryState::Sending;
        let claimed = Delivery { state: DeliveryState::Sending, at: until, attempts: owed.attempts.saturating_add(1), in_doubt, ..owed };
        let claimed = advance(&mut transaction, alert.clone(), claimed).await?;
        transaction.commit().await?;
        Ok(Some((notification, alert, claimed)))
    }

    async fn settle(&self, alert: Occurrence, settled: Delivery) -> Result<Delivery, StoreError> {
        let mut transaction = self.database.begin().await?;
        let settled = advance(&mut transaction, alert, settled).await?;
        transaction.commit().await?;
        Ok(settled)
    }

    pub async fn accepted<Evidence>(&self, evaluation: &Evaluation<Evidence>) -> Result<BTreeSet<AlertIdentity>, StoreError> {
        let accepted = sqlx::query_scalar(
            "
            select value from json_each(?1) as asked where exists (
                select 1 from monitoring_occurrence cross join json_each(record, '$.recipients') as recipient where alert = asked.value and recipient.value ->> '$.firing.state' = 'accepted'
            )
            ",
        );
        let alerts = evaluation.alerts.iter().map(|alert| evaluation.identity(alert)).collect::<Vec<_>>();
        Ok(contents(accepted.bind(Json(alerts)).fetch_all(&self.database.reader().await?).await?).into_iter().collect())
    }

    pub async fn unaccepted(&self, receivers: &[Receiver], within: Duration, now: Timestamp) -> Result<Vec<Occurrence>, StoreError> {
        let latest = |receiver: &Receiver| UnixNanos::from(now.saturating_sub(within.saturating_add(receiver.delay)).unwrap_or(Timestamp::MIN));
        let unaccepted = sqlx::query_scalar(
            "
            select record from monitoring_occurrence
            where queue <> '{}' and record ->> 'acknowledged' is null and exists (select 1 from json_each(?1) where queue -> key ->> 'permitted' <= value - (queue -> key ->> 'hold'))
                and not exists (select 1 from json_each(record, '$.recipients') where 'accepted' in (value ->> '$.firing.state', value ->> '$.recovery.state'))
            order by opened, occurrence
            ",
        );
        let asked = receivers.iter().map(|receiver| (receiver.id, latest(receiver))).collect::<BTreeMap<_, _>>();
        Ok(contents(unaccepted.bind(Json(asked)).fetch_all(&self.database.reader().await?).await?))
    }
}

async fn due(connection: impl SqliteExecutor<'_>, definition: &str, receiver: &Receiver, now: Timestamp) -> Result<Option<Notification>, StoreError> {
    let due = sqlx::query_scalar::<_, Json<Notification>>(
        "
        with queued as (
            select opened, occurrence, through, definition, alert, queue -> ?1 as next from monitoring_occurrence where queue <> '{}' and next is not null
        )
        select next ->> 'notification' from queued as own
        where max(next ->> 'permitted', next ->> 'attempt', ifnull((select until from monitoring_throttle where receiver = ?1), 0)) <= ?2 - (next ->> 'hold')
            and substr(definition || '/', 1, length(?3) + 1) = ?3 || '/'
            and not exists (select 1 from queued as former where former.alert = own.alert and (former.opened, former.occurrence) < (own.opened, own.occurrence))
        order by max(next ->> 'permitted', next ->> 'attempt'), through limit 1
        ",
    );
    let due = due.bind(receiver.id.to_string()).bind(UnixNanos::from(now.saturating_sub(receiver.delay).unwrap_or(Timestamp::MIN))).bind(definition);
    Ok(due.fetch_optional(connection).await?.map(|Json(notification)| notification))
}

async fn advance(connection: &mut SqliteConnection, mut alert: Occurrence, next: Delivery) -> Result<Delivery, StoreError> {
    let deliveries = alert.recipients.values_mut().flat_map(|recipient| iter::once(&mut recipient.firing).chain(&mut recipient.recovery));
    deliveries.filter(|delivery| delivery.id == next.id).for_each(|delivery| delivery.clone_from(&next));
    let advanced = merge(connection, [alert], Duration::ZERO).await?;
    Ok(advanced.iter().flat_map(Occurrence::deliveries).find(|delivery| delivery.id == next.id).cloned().unwrap_or(next))
}
