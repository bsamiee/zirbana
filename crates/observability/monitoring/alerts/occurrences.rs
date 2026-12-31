use core::cmp::{Reverse, minmax_by_key};
use core::{fmt, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::query::QueryScalar;
use sqlx::types::Json;
use sqlx_sqlite::{Sqlite, SqliteArguments, SqliteConnection, SqliteExecutor};
use uuid::Uuid;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::deliveries::{Delivery, DeliveryState, Recipient, Withheld};
use super::receivers::{Notification, Receiver};
use super::{Alert, AlertIdentity, AlertState, Coverage, Evaluation, Severity, labels, lies_within};
use crate::storage::{MonitoringStore, contents, expire};
use crate::thresholds::metrics::{Series, remember};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Occurrence {
    #[serde(rename = "occurrence")]
    pub id: Uuid,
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
    pub recipients: BTreeMap<Uuid, Recipient>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Silence {
    pub definition: String,
    pub rule: Option<String>,
    pub subject: BTreeMap<String, String>,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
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

fn has_labels(subject: &BTreeMap<String, String>, labels: &BTreeMap<String, String>) -> bool { labels.iter().all(|(label, value)| subject.get(label) == Some(value)) }

impl fmt::Display for Silence {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "silenced until {} · {}", self.until, self.rule.as_deref().unwrap_or("all rules"))?;
        [Some(&self.definition), self.reason.as_ref()].into_iter().flatten().filter(|part| !part.is_empty()).try_for_each(|part| write!(out, " · {part}"))?;
        write!(out, "{}", labels(&self.subject))
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct History {
    pub alerts: Vec<Occurrence>,
    pub silences: Vec<Silence>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [IDENTITY]

pub(super) fn identifier(parts: &impl Serialize) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, json!(parts).to_string().as_bytes()) }

impl AlertIdentity {
    fn new(definition: &str, Alert { rule, subject, .. }: &Alert<Value>) -> Self { Self { definition: definition.to_owned(), rule: rule.clone(), subject: subject.clone() } }

    fn occurrence(&self, opened: Timestamp) -> Uuid { identifier(&(self, opened.as_nanosecond().to_string())) }
}

// --- [EVALUATION]

impl<Evidence: Serialize> Evaluation<Evidence> {
    pub fn encode(&self) -> serde_json::Result<Evaluation<Value>> {
        let judged = self.alerts.iter().filter(|alert| self.rules.contains(&alert.rule)).map(|Alert { rule, subject, state, severity, since, evidence }| {
            Ok(Alert { rule: rule.clone(), subject: subject.clone(), state: *state, severity: *severity, since: *since, evidence: serde_json::to_value(evidence)? })
        });
        Ok(Evaluation { rules: self.rules.clone(), alerts: judged.collect::<serde_json::Result<_>>()?, coverage: self.coverage.clone() })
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

    fn applied(&self, definition: &str, stored: Vec<Occurrence>, receivers: &[Receiver], through: Timestamp) -> Vec<Occurrence> {
        let (open, ended): (Vec<_>, Vec<_>) = stored.into_iter().partition(Occurrence::is_open);
        let ended = ended.into_iter().map(|former| (former.alert, former.through)).into_grouping_map().max();
        let open = open.into_iter().map(|occurrence| (occurrence.alert.clone(), occurrence)).into_group_map().into_iter().collect::<BTreeMap<_, _>>();
        let alerts = self.alerts.iter().rev().map(|alert| (AlertIdentity::new(definition, alert), alert)).collect::<BTreeMap<_, _>>();
        let applied = open.into_iter().merge_join_by(alerts, |(known, _), (judged, _)| known.cmp(judged)).flat_map(|pair| {
            let (known, judged) = pair.left_and_right();
            let known = known.map_or_default(|(_, occurrences)| occurrences);
            let told = known.iter().flat_map(|occurrence| occurrence.recipients.keys().copied()).collect::<BTreeSet<_>>();
            let opened = judged.as_ref().filter(|(_, alert)| known.is_empty() && alert.state == AlertState::Firing).map(|(identity, alert)| {
                let opened = alert.since.map_or(through, |since| ended.get(identity).map_or(since, |ended| since.max(*ended)).min(through));
                let evidence = alert.evidence.clone();
                Occurrence {
                    id: identity.occurrence(opened),
                    alert: identity.clone(),
                    severity: alert.severity,
                    state: alert.state,
                    opened,
                    through,
                    acknowledged: None,
                    evidence,
                    recipients: BTreeMap::new(),
                }
            });
            let continued = known.into_iter().filter(|occurrence| occurrence.through < through).filter_map(|occurrence| {
                let alert = judged.as_ref().map(|(_, alert)| *alert);
                let state = alert.map(|alert| alert.state).max(self.default_state(&occurrence.alert.rule, &occurrence.alert.subject))?;
                let (severity, evidence) = alert.map_or((occurrence.severity, &occurrence.evidence), |alert| (alert.severity, &alert.evidence));
                Some(Occurrence { severity, state, through, evidence: evidence.clone(), ..occurrence })
            });
            let addressed = |occurrence: Occurrence| {
                let is_owed = |receiver: &&Receiver| occurrence.state == AlertState::Firing && receiver.minimum <= occurrence.severity && !told.contains(&receiver.id);
                let added = receivers.iter().filter(is_owed).map(|receiver| (receiver.id, Recipient { receiver: receiver.name.clone(), firing: occurrence.delivery(receiver.id), recovery: None }));
                let added = added.collect::<Vec<_>>();
                Occurrence { recipients: iter::chain(occurrence.recipients, added).collect(), ..occurrence }
            };
            continued.chain(opened).map(addressed).collect::<Vec<_>>()
        });
        applied.collect()
    }
}

// --- [TRANSITIONS]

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

    fn delivery(&self, receiver: Uuid) -> Delivery { Delivery { id: identifier(&(self.id, receiver, self.is_open())), queued: self.through, at: self.through, .. } }

    fn silenced(&self, silences: &[Silence]) -> Option<Timestamp> { silences.iter().filter(|silence| silence.covers(self)).map(|silence| silence.until).max() }
}

// --- [REVISIONS]

pub(super) fn named(occurrence: Uuid) -> QueryScalar<'static, Sqlite, Json<Occurrence>, SqliteArguments> {
    sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE occurrence = ?").bind(occurrence.to_string())
}

pub(super) async fn revise<Revised: IntoIterator<Item = Occurrence>>(
    connection: &mut SqliteConnection,
    stored: QueryScalar<'_, Sqlite, Json<Occurrence>, SqliteArguments>,
    wait: Duration,
    change: impl FnOnce(Vec<Occurrence>) -> Revised,
) -> Result<Vec<Occurrence>, StoreError> {
    #[derive(Serialize)]
    struct Queued {
        receiver: Uuid,
        notification: Notification,
        permitted: UnixNanos,
        attempt: UnixNanos,
        hold: i64,
    }

    #[derive(Serialize)]
    struct Row {
        opened: UnixNanos,
        through: UnixNanos,
        transition: Uuid,
        queue: Vec<Queued>,
        record: Occurrence,
    }

    let changed = change(contents(stored.fetch_all(&mut *connection).await?)).into_iter().collect::<Vec<_>>();
    let overlapping = sqlx::query_scalar(
        "
        WITH RECURSIVE near (occurrence, definition, rule, subject, opened) AS (
            SELECT value ->> '$[0]', value ->> '$[1].definition', value ->> '$[1].rule', value -> '$[1].subject', value ->> '$[2]' FROM json_each(?1)
            UNION SELECT other.occurrence, other.definition, other.rule, other.subject, other.opened
            FROM near JOIN monitoring_occurrence AS other USING (definition, rule, subject) WHERE other.open OR other.through > near.opened
        )
        SELECT record FROM monitoring_occurrence WHERE occurrence IN (SELECT occurrence FROM near EXCEPT SELECT value ->> '$[0]' FROM json_each(?1))
        ",
    );
    let known = changed.iter().map(|occurrence| (occurrence.id, &occurrence.alert, UnixNanos::from(occurrence.opened))).collect::<Vec<_>>();
    let siblings = contents(overlapping.bind(Json(known)).fetch_all(&mut *connection).await?);
    let silences = silences(&mut *connection).await?;
    let alerts = iter::chain(changed, siblings).sorted_by(|one, other| (&one.alert, one.opened, one.id).cmp(&(&other.alert, other.opened, other.id))).collect::<Vec<_>>();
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
            let since = if firing { opened } else { queued };
            Some(Queued {
                receiver,
                notification: Notification { delivery, occurrence, alert: record.alert.clone(), firing, since, through: queued, severity, evidence: record.evidence.clone() },
                permitted: silenced.filter(|_| firing).map_or(queued, |until| until.max(queued)).into(),
                attempt: attempt.into(),
                hold: i64::try_from(wait.as_nanos()).unwrap_or(i64::MAX),
            })
        });
        Row { opened: record.opened.into(), through: record.through.into(), transition: record.transition(), queue: queue.collect(), record }
    });
    let rows = rows.collect::<Vec<_>>();
    let save = sqlx::query(
        "
        INSERT INTO monitoring_occurrence (occurrence, opened, through, transition, record)
        SELECT value ->> '$.record.occurrence', value ->> 'opened', value ->> 'through', value ->> 'transition', value -> 'record' FROM json_each(?1) WHERE TRUE
        ON CONFLICT (occurrence) DO UPDATE SET opened = excluded.opened, through = excluded.through, transition = excluded.transition, record = excluded.record;
        DELETE FROM monitoring_queue
        WHERE occurrence IN (SELECT value ->> '$.record.occurrence' FROM json_each(?1))
            AND delivery NOT IN (SELECT next.value ->> '$.notification.delivery' FROM json_each(?1) AS saved CROSS JOIN json_each(saved.value, '$.queue') AS next);
        INSERT INTO monitoring_queue (occurrence, delivery, receiver, notification, permitted, attempt, hold)
        SELECT next.value ->> '$.notification.occurrence', next.value ->> '$.notification.delivery', next.value ->> 'receiver', next.value -> 'notification',
            next.value ->> 'permitted', next.value ->> 'attempt', next.value ->> 'hold'
        FROM json_each(?1) AS saved CROSS JOIN json_each(saved.value, '$.queue') AS next WHERE TRUE
        ON CONFLICT (occurrence, delivery) DO UPDATE SET permitted = excluded.permitted, attempt = excluded.attempt;
        ",
    );
    save.bind(Json(&rows)).execute(connection).await?;
    Ok(rows.into_iter().map(|row| row.record).collect())
}

// --- [OBSERVATIONS]

impl MonitoringStore {
    pub async fn observe<Evidence: Serialize>(&self, definition: &str, evaluation: &Evaluation<Evidence>, through: Timestamp, receivers: &[Receiver]) -> Result<(), StoreError> {
        let evaluation = evaluation.encode().map_err(|source| sqlx::Error::Encode(source.into()))?;
        let mut transaction = self.begin().await?;
        apply(&mut transaction, definition, &evaluation, through, receivers, Duration::ZERO).await?;
        Ok(transaction.commit().await?)
    }

    // --- [DEFINITIONS]

    pub async fn retain_definitions(&self, parent: &str, kept: &BTreeSet<String>, through: Timestamp) -> Result<(), StoreError> {
        let retired = sqlx::query_scalar::<_, String>(
            "
            SELECT definition FROM (SELECT definition FROM monitoring_evaluation WHERE series <> '[]' UNION SELECT definition FROM monitoring_occurrence WHERE open)
            WHERE substr(definition || '/', 1, length(?1) + 1) = ?1 || '/' AND NOT EXISTS (SELECT 1 FROM json_each(?2) WHERE substr(definition || '/', 1, length(value) + 1) = value || '/')
            ",
        );
        for definition in retired.bind(parent).bind(Json(kept)).fetch_all(&self.database.reader().await?).await? {
            self.observe(&definition, &Evaluation::<Value>::default(), through, &[]).await?;
        }
        Ok(())
    }

    // --- [HISTORY]

    pub async fn history(&self, active: bool, since: Option<Timestamp>, limit: NonZero<u32>, now: Timestamp) -> Result<History, StoreError> {
        let mut snapshot = self.database.reader().await?.begin().await?;
        let alerts = sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE (NOT ?1 OR open) AND (?2 IS NULL OR through >= ?2) ORDER BY through DESC, occurrence LIMIT ?3");
        let alerts = contents(alerts.bind(active).bind(since.map(UnixNanos::from)).bind(limit.get()).fetch_all(&mut *snapshot).await?);
        Ok(History { alerts, silences: silences(&mut *snapshot).await?.into_iter().filter(|silence| silence.until > now).collect() })
    }

    // --- [OPERATORS]

    pub async fn acknowledge_alert(&self, occurrence: Uuid, now: Timestamp) -> Result<Option<Occurrence>, StoreError> {
        let mut transaction = self.begin().await?;
        let acknowledged = revise(&mut transaction, named(occurrence), Duration::ZERO, |stored| {
            stored.into_iter().filter(Occurrence::is_open).map(move |open| Occurrence { acknowledged: open.acknowledged.or(Some(now)), ..open })
        });
        let acknowledged = acknowledged.await?.into_iter().find(|alert| alert.id == occurrence);
        transaction.commit().await?;
        Ok(acknowledged)
    }

    pub async fn silence(&self, silence: &Silence) -> Result<(), StoreError> {
        let mut transaction = self.begin().await?;
        enforce(&mut transaction, silence).await?;
        Ok(transaction.commit().await?)
    }
}

pub(super) async fn apply(connection: &mut SqliteConnection, definition: &str, evaluation: &Evaluation<Value>, through: Timestamp, receivers: &[Receiver], wait: Duration) -> Result<(), StoreError> {
    let (Evaluation { alerts, coverage, .. }, until) = (evaluation, UnixNanos::from(through));
    let accepted = sqlx::query_scalar::<_, Json<Vec<Series>>>(
        "
        INSERT INTO monitoring_evaluation (definition, through, continued) VALUES (?1, ?2, ?3)
        ON CONFLICT (definition) DO UPDATE SET through = excluded.through, continued = excluded.continued WHERE excluded.through > through OR (excluded.through = through AND continued)
        RETURNING series
        ",
    );
    let accepted = accepted.bind(definition).bind(until).bind(!matches!(coverage, Coverage::Except(_))).fetch_optional(&mut *connection).await?;
    let Some(Json(known)) = accepted else { return Ok(()) };
    let stored = sqlx::query_scalar(
        "
        SELECT record FROM monitoring_occurrence
        WHERE definition = ?1 AND open AND (?3 AND through < ?2 OR (rule, subject) IN (SELECT value ->> 'rule', value -> 'subject' FROM json_each(?4)))
        UNION ALL SELECT record FROM json_each(?5) AS began CROSS JOIN monitoring_occurrence
        WHERE (definition, rule, subject) = (?1, began.value ->> '$[0]', began.value -> '$[1]') AND NOT open AND through > began.value ->> '$[2]'
        ",
    );
    let began = alerts.iter().filter_map(|alert| Some((&alert.rule, &alert.subject, UnixNanos::from(alert.since?)))).collect::<Vec<_>>();
    let stored = stored.bind(definition).bind(until).bind(*coverage != Coverage::Continued).bind(Json(alerts)).bind(Json(began));
    revise(connection, stored, wait, |stored| evaluation.applied(definition, stored, receivers, through)).await?;
    let kept = known.into_iter().filter(|series| evaluation.default_state(&series.rule, &series.subject) != Some(AlertState::Clear));
    remember(&mut *connection, definition, kept.chain(alerts.iter().map(|alert| Series::new(&alert.rule, &alert.subject, &alert.evidence)))).await?;
    expire(connection, through).await
}

pub(super) async fn enforce(connection: &mut SqliteConnection, silence: &Silence) -> Result<(), StoreError> {
    let save = sqlx::query("INSERT OR IGNORE INTO monitoring_silence (record, until) VALUES (?, ?)");
    save.bind(Json(silence)).bind(UnixNanos::from(silence.until)).execute(&mut *connection).await?;
    let queued = sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE occurrence IN (SELECT occurrence FROM monitoring_queue)");
    revise(connection, queued, Duration::ZERO, |queued| queued.into_iter().filter(move |occurrence| silence.covers(occurrence))).await.map(drop)
}

async fn silences(connection: impl SqliteExecutor<'_>) -> Result<Vec<Silence>, StoreError> {
    Ok(contents(sqlx::query_scalar("SELECT record FROM monitoring_silence ORDER BY until, record").fetch_all(connection).await?))
}
