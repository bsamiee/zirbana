use core::cmp::{Reverse, minmax_by_key};
use core::{fmt, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx_sqlite::{SqliteConnection, SqliteExecutor};
use uuid::Uuid;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::deliveries::{Delivery, DeliveryState, Recipient, Withheld};
use super::receivers::{Notification, Receiver};
use super::{Alert, AlertIdentity, AlertState, Coverage, Evaluation, Severity, labels};
use crate::storage::{MonitoringStore, contents, expire};
use crate::thresholds::metrics::{Series, remember};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Occurrence {
    #[serde(rename = "occurrence")]
    pub id: Uuid,
    pub alert: AlertIdentity,
    pub severity: Severity = Severity::Warning,
    pub state: AlertState = AlertState::Clear,
    #[schemars(with = "String")]
    pub opened: Timestamp,
    #[schemars(with = "String")]
    pub through: Timestamp = Timestamp::MIN,
    #[schemars(with = "Option<String>")]
    pub acknowledged: Option<Timestamp> = None,
    pub evidence: Value = Value::Null,
    pub recipients: BTreeMap<Uuid, Recipient> = BTreeMap::new(),
}

impl Occurrence {
    pub fn is_open(&self) -> bool { self.state != AlertState::Clear }
    pub fn deliveries(&self) -> impl Iterator<Item = &Delivery> { self.recipients.values().flat_map(Recipient::deliveries) }

    pub(super) fn transition(&self) -> Uuid {
        let deliveries = self.deliveries().map(|delivery| (delivery.id, delivery.state, delivery.in_doubt, (delivery.state == DeliveryState::Throttled).then_some(delivery.at)));
        identifier(&(self.id, self.severity, (!self.is_open()).then_some(self.through), self.acknowledged, deliveries.collect::<Vec<_>>()))
    }

    pub(super) fn merged(self, other: Self) -> Self {
        let position = |occurrence: &Self| ((!occurrence.is_open()).then_some(Reverse(occurrence.through)), occurrence.through);
        let [former, current] = minmax_by_key(self, other, position);
        let recipients = iter::chain(former.recipients, current.recipients).into_grouping_map().reduce(|one, _, other| one.merged(other));
        Self { acknowledged: former.acknowledged.into_iter().chain(current.acknowledged).min(), recipients: recipients.into_iter().collect(), ..current }
    }

    fn silenced(&self, silences: &[Silence]) -> Option<Timestamp> { silences.iter().filter(|silence| silence.covers(self)).map(|silence| silence.until).max() }
    fn delivery(&self, receiver: Uuid) -> Delivery { Delivery { id: identifier(&(self.id, receiver, self.is_open())), queued: self.through, at: self.through, .. } }

    fn reviewed(&self, silences: &[Silence], elders: &[Self], younger: &[Self]) -> Self {
        let is_over = !self.is_open();
        let ends_silenced = is_over && self.silenced(silences) > Some(self.through);
        let is_accepted = self.recipients.values().any(|recipient| recipient.firing.state == DeliveryState::Accepted);
        let overlaps = |other: &&Self| match (is_over, other.is_open()) {
            (true, is_open) => other.opened < self.through && (is_open || other.through > self.opened),
            (false, is_open) => is_open || other.through >= self.through,
        };
        let recipients = self.recipients.iter().map(|(id, Recipient { receiver, firing, recovery })| {
            let among = |others: &[Self], knows: fn(&Delivery) -> bool| {
                let known = others.iter().filter(overlaps).find(|other| other.recipients.get(id).is_some_and(|recipient| knows(&recipient.firing)));
                known.map(|other| Withheld::Repeats(other.id))
            };
            let reasons = [
                self.acknowledged.map(|_| Withheld::Acknowledged),
                ends_silenced.then_some(Withheld::Silenced),
                among(elders, Delivery::is_told).or_else(|| among(younger, Delivery::is_heard)).filter(|_| !firing.in_doubt),
                (is_over && firing.state == DeliveryState::Refused && (is_accepted || firing.in_doubt)).then_some(Withheld::Refused),
            ];
            let withheld = reasons.into_iter().flatten().next().filter(|_| !matches!(firing.state, DeliveryState::Sending | DeliveryState::Accepted));
            let firing = Delivery { withheld, ..firing.clone() };
            let recovery = (is_over && firing.is_told()).then(|| recovery.clone().unwrap_or_else(|| self.delivery(*id)));
            (*id, Recipient { receiver: receiver.clone(), firing, recovery })
        });
        Self { recipients: recipients.collect(), ..self.clone() }
    }
}

impl fmt::Display for Occurrence {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { id, alert, severity, state, opened, through, acknowledged, recipients, .. } = self;
        write!(out, "{id} · {severity} alert {alert} · opened {opened}")?;
        match state {
            AlertState::Clear => write!(out, " · recovered {through}"),
            AlertState::Undetermined | AlertState::Firing => write!(out, " · {state}"),
        }?;
        acknowledged.iter().try_for_each(|at| write!(out, " · acknowledged {at}"))?;
        recipients.values().try_for_each(|Recipient { receiver, firing, recovery }| {
            write!(out, " · {receiver} firing {firing}")?;
            recovery.iter().try_for_each(|recovery| write!(out, " · {receiver} recovery {recovery}"))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct Silence {
    pub definition: String,
    pub rule: Option<String>,
    pub subject: BTreeMap<String, String>,
    #[schemars(with = "String")]
    pub until: Timestamp,
    #[schemars(with = "String")]
    pub created: Timestamp,
    pub reason: Option<String>,
}

impl Silence {
    fn covers(&self, Occurrence { alert, state, through, .. }: &Occurrence) -> bool {
        lies_within(&alert.definition, &self.definition)
            && self.rule.as_ref().is_none_or(|rule| *rule == alert.rule)
            && has_labels(&alert.subject, &self.subject)
            && (*state != AlertState::Clear || self.created <= *through)
    }
}

impl fmt::Display for Silence {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "silenced until {} · {}", self.until, self.rule.as_deref().unwrap_or("all rules"))?;
        [Some(&self.definition), self.reason.as_ref()].into_iter().flatten().filter(|part| !part.is_empty()).try_for_each(|part| write!(out, " · {part}"))?;
        write!(out, "{}", labels(&self.subject))
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct History {
    pub alerts: Vec<Occurrence>,
    pub silences: Vec<Silence>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [IDENTITY]

pub(super) fn identifier(parts: &impl Serialize) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, json!(parts).to_string().as_bytes()) }

fn has_labels(subject: &BTreeMap<String, String>, labels: &BTreeMap<String, String>) -> bool { labels.iter().all(|(label, value)| subject.get(label) == Some(value)) }
pub(super) fn lies_within(path: &str, parent: &str) -> bool { path.strip_prefix(parent).is_some_and(|rest| parent.is_empty() || rest.is_empty() || rest.starts_with('/')) }

// --- [EVALUATIONS]

impl<Evidence> Evaluation<Evidence> {
    pub(super) fn identity(&self, alert: &Alert<Evidence>) -> AlertIdentity { AlertIdentity { definition: self.definition.clone(), rule: alert.rule.clone(), subject: alert.subject.clone() } }
}

impl<Evidence: Serialize> Evaluation<Evidence> {
    pub fn encode(&self) -> Result<Evaluation<Value>, StoreError> {
        let encoded = serde_json::to_value(self).and_then(Evaluation::<Value>::deserialize).map_err(|source| sqlx::Error::Encode(source.into()))?;
        let alerts = encoded.alerts.into_iter().filter(|alert| self.rules.contains(&alert.rule)).collect();
        Ok(Evaluation { alerts, ..encoded })
    }
}

impl Coverage {
    pub(crate) fn is_unread(&self, subject: &BTreeMap<String, String>) -> bool {
        let covers = |source: &BTreeMap<String, String>| source.iter().all(|(label, value)| subject.get(label).is_some_and(|stated| lies_within(stated, value)));
        match self {
            Self::Except(unread) => unread.iter().any(covers),
            Self::Only(_) | Self::Continued => false,
        }
    }
}

impl Evaluation<Value> {
    fn default_state(&self, rule: &str, subject: &BTreeMap<String, String>) -> Option<AlertState> {
        match &self.coverage {
            Coverage::Except(_) if self.rules.contains(rule) && self.coverage.is_unread(subject) => Some(AlertState::Undetermined),
            Coverage::Except(_) => Some(AlertState::Clear),
            Coverage::Only(labels) => has_labels(subject, labels).then_some(AlertState::Clear),
            Coverage::Continued => None,
        }
    }

    fn applied(&self, stored: Vec<Occurrence>, receivers: &[Receiver]) -> Vec<Occurrence> {
        let through = self.through;
        let (open, ended): (Vec<_>, Vec<_>) = stored.into_iter().partition(Occurrence::is_open);
        let ended = ended.into_iter().map(|former| (former.alert, former.through)).into_grouping_map().max();
        let open = open.into_iter().map(|occurrence| (occurrence.alert.clone(), occurrence)).into_group_map().into_iter().collect::<BTreeMap<_, _>>();
        let alerts = self.alerts.iter().rev().map(|alert| (self.identity(alert), alert)).collect::<BTreeMap<_, _>>();
        let applied = open.into_iter().merge_join_by(alerts, |(known, _), (judged, _)| known.cmp(judged)).flat_map(|pair| {
            let (known, judged) = pair.left_and_right();
            let known = known.map_or_default(|(_, occurrences)| occurrences);
            let told = known.iter().flat_map(|occurrence| occurrence.recipients.keys().copied()).collect::<BTreeSet<_>>();
            let opened = judged.as_ref().filter(|(_, alert)| known.is_empty() && alert.state == AlertState::Firing).map(|(identity, alert)| {
                let opened = alert.since.map_or(through, |since| ended.get(identity).map_or(since, |ended| since.max(*ended)).min(through));
                Occurrence { id: identifier(&(identity, opened.as_nanosecond().to_string())), alert: identity.clone(), opened, .. }
            });
            let current = known.into_iter().filter(|occurrence| occurrence.through < through).chain(opened).filter_map(|occurrence| {
                let alert = judged.as_ref().map(|(_, alert)| *alert);
                let state = alert.map(|alert| alert.state).max(self.default_state(&occurrence.alert.rule, &occurrence.alert.subject))?;
                let (severity, evidence) = alert.map_or((occurrence.severity, &occurrence.evidence), |alert| (alert.severity, &alert.evidence));
                let occurrence = Occurrence { severity, state, through, evidence: evidence.clone(), ..occurrence };
                let is_owed = |receiver: &&Receiver| state == AlertState::Firing && receiver.minimum <= severity && !told.contains(&receiver.id);
                let added = receivers.iter().filter(is_owed).map(|receiver| (receiver.id, Recipient { receiver: receiver.name.clone(), firing: occurrence.delivery(receiver.id), recovery: None }));
                let added = added.collect::<Vec<_>>();
                Some(Occurrence { recipients: iter::chain(occurrence.recipients, added).collect(), ..occurrence })
            });
            current.collect::<Vec<_>>()
        });
        applied.collect()
    }
}

// --- [STORE]

impl MonitoringStore {
    pub async fn observe<Evidence: Serialize>(&self, evaluation: &Evaluation<Evidence>, receivers: &[Receiver]) -> Result<(), StoreError> {
        let evaluation = evaluation.encode()?;
        let mut transaction = self.database.begin().await?;
        apply(&mut transaction, &evaluation, receivers, Duration::ZERO).await?;
        Ok(transaction.commit().await?)
    }

    pub async fn retain_definitions(&self, parent: &str, kept: &BTreeSet<String>, through: Timestamp) -> Result<(), StoreError> {
        let used = "select definition from monitoring_evaluation where series <> '[]' union select definition from monitoring_occurrence where open";
        let used = sqlx::query_scalar::<_, String>(used).fetch_all(&self.database.reader().await?).await?;
        for definition in used.into_iter().filter(|used| lies_within(used, parent) && !kept.iter().any(|kept| lies_within(used, kept))) {
            self.observe(&Evaluation::<()> { definition, through, coverage: Coverage::default(), .. }, &[]).await?;
        }
        Ok(())
    }

    pub async fn history(&self, active: bool, since: Option<Timestamp>, limit: NonZero<u32>, now: Timestamp) -> Result<History, StoreError> {
        let mut snapshot = self.database.reader().await?.begin().await?;
        let alerts = sqlx::query_scalar("select record from monitoring_occurrence where (not ?1 or open) and through >= ifnull(?2, -1 << 63) order by through desc, occurrence limit ?3");
        let alerts = contents(alerts.bind(active).bind(since.map(UnixNanos::from)).bind(limit.get()).fetch_all(&mut *snapshot).await?);
        Ok(History { alerts, silences: silences(&mut *snapshot).await?.into_iter().filter(|silence| silence.until > now).collect() })
    }

    pub async fn acknowledge_alert(&self, occurrence: Uuid, now: Timestamp) -> Result<Option<Occurrence>, StoreError> {
        let mut transaction = self.database.begin().await?;
        let open = stored(&mut *transaction, occurrence).await?.filter(Occurrence::is_open);
        let acknowledged = open.map(|open| Occurrence { acknowledged: open.acknowledged.or(Some(now)), ..open });
        let acknowledged = merge(&mut transaction, acknowledged, Duration::ZERO).await?.into_iter().find(|alert| alert.id == occurrence);
        transaction.commit().await?;
        Ok(acknowledged)
    }

    pub async fn silence(&self, silence: &Silence) -> Result<(), StoreError> {
        let mut transaction = self.database.begin().await?;
        enforce(&mut transaction, silence).await?;
        Ok(transaction.commit().await?)
    }
}

pub(super) async fn apply(connection: &mut SqliteConnection, evaluation: &Evaluation<Value>, receivers: &[Receiver], wait: Duration) -> Result<(), StoreError> {
    let Evaluation { definition, through, alerts, coverage, .. } = evaluation;
    let until = UnixNanos::from(*through);
    let accepted = sqlx::query_scalar::<_, Json<Vec<Series>>>(
        "
        insert into monitoring_evaluation (definition, through, continued) values (?1, ?2, ?3)
        on conflict (definition) do update set through = excluded.through, continued = excluded.continued where excluded.through > through or (excluded.through = through and continued)
        returning series
        ",
    );
    let accepted = accepted.bind(definition).bind(until).bind(!matches!(coverage, Coverage::Except(_))).fetch_optional(&mut *connection).await?;
    let Some(Json(known)) = accepted else { return Ok(()) };
    let stored = sqlx::query_scalar(
        "
        select record from monitoring_occurrence where definition = ?1 and open and (?3 and through < ?2 or alert in (select value -> 0 from json_each(?4)))
        union all
        select record from json_each(?4) as judged cross join monitoring_occurrence where alert = judged.value -> 0 and not open and through > judged.value ->> 1
        ",
    );
    let judged = alerts.iter().map(|alert| (evaluation.identity(alert), alert.since.map(UnixNanos::from))).collect::<Vec<_>>();
    let stored = stored.bind(definition).bind(until).bind(*coverage != Coverage::Continued).bind(Json(judged)).fetch_all(&mut *connection).await?;
    merge(connection, evaluation.applied(contents(stored), receivers), wait).await?;
    let kept = known.into_iter().filter(|series| evaluation.default_state(&series.rule, &series.subject) != Some(AlertState::Clear));
    remember(&mut *connection, definition, kept.chain(alerts.iter().map(|alert| Series::new(&alert.rule, &alert.subject, &alert.evidence)))).await?;
    expire(connection, *through).await
}

pub(super) async fn enforce(connection: &mut SqliteConnection, silence: &Silence) -> Result<(), StoreError> {
    let save = sqlx::query("insert or ignore into monitoring_silence (record, until) values (?, ?)");
    save.bind(Json(silence)).bind(UnixNanos::from(silence.until)).execute(&mut *connection).await?;
    let queued = sqlx::query_scalar("select record from monitoring_occurrence where queue <> '{}'").fetch_all(&mut *connection).await?;
    merge(connection, contents::<Occurrence>(queued).into_iter().filter(|occurrence| silence.covers(occurrence)), Duration::ZERO).await.map(drop)
}

pub(super) async fn merge(connection: &mut SqliteConnection, changed: impl IntoIterator<Item = Occurrence>, wait: Duration) -> Result<Vec<Occurrence>, StoreError> {
    #[derive(Serialize, Deserialize)]
    struct Queued {
        delivery: Uuid,
        notification: String,
        permitted: UnixNanos,
        attempt: UnixNanos,
        hold: i64,
    }

    #[derive(Serialize)]
    struct Row {
        opened: UnixNanos,
        through: UnixNanos,
        transition: Uuid,
        queue: BTreeMap<Uuid, Queued>,
        record: Occurrence,
    }

    let changed = changed.into_iter().collect::<Vec<_>>();
    hold_back(&mut *connection, &changed).await?;
    let overlapping = sqlx::query_as::<_, (Json<Occurrence>, Json<BTreeMap<Uuid, Queued>>)>(
        "
        with recursive near (occurrence, alert, opened) as (
            select value ->> 0, value -> 1, value ->> 2 from json_each(?)
            union
            select other.occurrence, other.alert, other.opened from near join monitoring_occurrence as other using (alert) where other.open or other.through > near.opened
        )
        select record, queue from monitoring_occurrence where occurrence in (select occurrence from near)
        ",
    );
    let starts = changed.iter().map(|occurrence| (occurrence.id, &occurrence.alert, UnixNanos::from(occurrence.opened))).collect::<Vec<_>>();
    let known = overlapping.bind(Json(starts)).fetch_all(&mut *connection).await?;
    let (known, queues): (Vec<_>, Vec<_>) = known.into_iter().map(|(Json(known), Json(queue))| (known, queue)).unzip();
    let mut waiting = queues.into_iter().flatten().map(|(_, Queued { delivery, notification, hold, .. })| (delivery, (notification, hold))).collect::<BTreeMap<_, _>>();
    let alerts = iter::chain(known, changed).into_grouping_map_by(|occurrence| occurrence.id).reduce(|former, _, later| former.merged(later));
    let silences = silences(&mut *connection).await?;
    let alerts = alerts.into_values().sorted_by(|one, other| (&one.alert, one.opened, one.id).cmp(&(&other.alert, other.opened, other.id))).collect::<Vec<_>>();
    let reviewed = alerts.chunk_by(|one, other| one.alert == other.alert).flat_map(|siblings| {
        siblings.iter().enumerate().fold(Vec::new(), |elders, (place, occurrence)| {
            let reviewed = occurrence.reviewed(&silences, &elders, siblings.get(place + 1..).unwrap_or_default());
            iter::chain(elders, [reviewed]).collect()
        })
    });
    let rows = reviewed.map(|record| {
        let silenced = record.silenced(&silences);
        let queue = record.recipients.iter().filter_map(|(&receiver, recipient)| {
            let &Delivery { id: delivery, queued, at: attempt, .. } = recipient.deliveries().find(|delivery| delivery.is_owed())?;
            let Occurrence { id: occurrence, opened, severity, .. } = record;
            let firing = delivery == recipient.firing.id;
            let (since, permitted) = if firing { (opened, silenced.map_or(queued, |until| until.max(queued)).into()) } else { (queued, queued.into()) };
            let first = || {
                let notification = Notification { delivery, occurrence, alert: record.alert.clone(), firing, since, through: queued, severity, evidence: record.evidence.clone() };
                (json!(notification).to_string(), i64::try_from(wait.as_nanos()).unwrap_or(i64::MAX))
            };
            let (notification, hold) = waiting.remove(&delivery).unwrap_or_else(first);
            Some((receiver, Queued { delivery, notification, permitted, attempt: attempt.into(), hold }))
        });
        Row { opened: record.opened.into(), through: record.through.into(), transition: record.transition(), queue: queue.collect(), record }
    });
    let rows = rows.collect::<Vec<_>>();
    let save = sqlx::query(
        "
        insert into monitoring_occurrence (occurrence, opened, through, transition, record, queue)
        select value ->> '$.record.occurrence', value ->> 'opened', value ->> 'through', value ->> 'transition', value -> 'record', value -> 'queue' from json_each(?) where true
        on conflict (occurrence) do update set through = excluded.through, transition = excluded.transition, record = excluded.record, queue = excluded.queue
        ",
    );
    save.bind(Json(&rows)).execute(connection).await?;
    Ok(rows.into_iter().map(|row| row.record).collect())
}

async fn hold_back(connection: &mut SqliteConnection, alerts: &[Occurrence]) -> Result<(), StoreError> {
    let deliveries = alerts.iter().flat_map(|alert| &alert.recipients).flat_map(|(receiver, recipient)| recipient.deliveries().map(move |delivery| (receiver, delivery)));
    let throttled = deliveries.filter(|(_, delivery)| delivery.state == DeliveryState::Throttled).map(|(receiver, delivery)| (receiver, UnixNanos::from(delivery.at))).into_grouping_map().max();
    let throttle =
        sqlx::query("insert into monitoring_throttle (receiver, until) select key, value from json_each(?) where true on conflict (receiver) do update set until = max(until, excluded.until)");
    throttle.bind(Json(throttled)).execute(connection).await?;
    Ok(())
}

pub(super) async fn stored(connection: impl SqliteExecutor<'_>, occurrence: Uuid) -> Result<Option<Occurrence>, StoreError> {
    let stored = sqlx::query_scalar::<_, Json<Occurrence>>("select record from monitoring_occurrence where occurrence = ?");
    Ok(stored.bind(occurrence.to_string()).fetch_optional(connection).await?.map(|Json(occurrence)| occurrence))
}

async fn silences(connection: impl SqliteExecutor<'_>) -> Result<Vec<Silence>, StoreError> {
    Ok(contents(sqlx::query_scalar("select record from monitoring_silence order by until, record").fetch_all(connection).await?))
}
