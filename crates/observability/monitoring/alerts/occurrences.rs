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

use super::deliveries::{Delivery, DeliveryState, Recipient};
use super::receivers::{Notice, Notification, Receiver};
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
        let (open, recovered): (Vec<_>, Vec<_>) = stored.into_iter().partition(Occurrence::is_open);
        let alerts = self.alerts.iter().rev().map(|alert| ((&alert.rule, &alert.subject), alert)).collect::<BTreeMap<_, _>>();
        let continued = open.iter().filter(|occurrence| occurrence.through < through).filter_map(|occurrence| {
            let AlertIdentity { rule, subject, .. } = &occurrence.alert;
            let alert = alerts.get(&(rule, subject));
            let state = alert.map(|alert| alert.state).max(self.default_state(rule, subject))?;
            let (severity, evidence) = alert.map_or((occurrence.severity, &occurrence.evidence), |alert| (alert.severity, &alert.evidence));
            Some(Occurrence { severity, state, through, evidence: evidence.clone(), ..occurrence.clone() })
        });
        let known = open.iter().map(|occurrence| (&occurrence.alert.rule, &occurrence.alert.subject)).collect::<BTreeSet<_>>();
        let opened = alerts.iter().filter(|(identity, alert)| alert.state == AlertState::Firing && !known.contains(*identity)).map(|(_, alert)| {
            let identity = AlertIdentity::new(definition, alert);
            let began = alert.since.filter(|since| *since < through).map(|since| (identity.occurrence(since), since)).filter(|(id, _)| recovered.iter().all(|former| former.id != *id));
            let (id, opened) = began.unwrap_or_else(|| (identity.occurrence(through), through));
            let evidence = alert.evidence.clone();
            Occurrence { id, alert: identity, severity: alert.severity, state: AlertState::Firing, opened, through, acknowledged: None, evidence, recipients: BTreeMap::new() }
        });
        let told = open.iter().flat_map(|occurrence| occurrence.recipients.keys().map(move |receiver| (&occurrence.alert, receiver))).collect::<BTreeSet<_>>();
        let addressed = |occurrence: Occurrence| {
            let is_owed = |receiver: &&Receiver| occurrence.state == AlertState::Firing && receiver.minimum <= occurrence.severity && !told.contains(&(&occurrence.alert, &receiver.id));
            let added = receivers.iter().filter(is_owed).map(|receiver| (receiver.id, Recipient { receiver: receiver.name.clone(), firing: occurrence.delivery(receiver.id), recovery: None }));
            let added = added.collect::<Vec<_>>();
            Occurrence { recipients: iter::chain(occurrence.recipients, added).collect(), ..occurrence }
        };
        continued.chain(opened).map(addressed).collect()
    }
}

// --- [TRANSITIONS]

impl Occurrence {
    pub fn is_open(&self) -> bool { self.state != AlertState::Clear }

    pub(super) fn transition(&self) -> Uuid {
        let deliveries = self.recipients.values().flat_map(Recipient::deliveries).map(|delivery| (delivery.id, delivery.completed_parts, delivery.in_doubt, delivery.state));
        identifier(&(self.id, self.severity, self.is_open(), self.acknowledged, deliveries.collect::<Vec<_>>()))
    }

    pub(super) fn merged(self, other: Self) -> Self {
        let position = |occurrence: &Self| ((!occurrence.is_open()).then_some(Reverse(occurrence.through)), occurrence.through);
        let [former, current] = minmax_by_key(self, other, position);
        let recipients = iter::chain(former.recipients, current.recipients).into_grouping_map().reduce(|one, _, other| one.merged(other));
        Self { acknowledged: former.acknowledged.into_iter().chain(current.acknowledged).min(), recipients: recipients.into_iter().collect(), ..current }
    }

    pub(super) fn revised(mut self, receiver: &Uuid, revise: impl FnOnce(&Delivery) -> Option<Delivery>) -> Option<Self> {
        let owed = self.recipients.get_mut(receiver)?.owed_mut()?;
        *owed = revise(owed)?;
        Some(self)
    }

    fn reviewed(self, silences: &[Silence], elders: &[Self], at: Timestamp) -> Self {
        let is_over = !self.is_open();
        let is_muted = self.acknowledged.is_some() || is_over && self.silenced(silences) > Some(self.through);
        let is_accepted = self.recipients.values().any(|recipient| recipient.firing.state == DeliveryState::Accepted);
        let is_told = |firing: &Delivery| firing.is_heard() || firing.notice.is_some();
        let recipients = self.recipients.clone().into_iter().map(|(id, Recipient { receiver, firing, recovery })| {
            let is_repeated = || elders.iter().filter(|elder| elder.is_open()).filter_map(|elder| elder.recipients.get(&id)).any(|elder| is_told(&elder.firing));
            let is_silent = || is_muted || !firing.is_heard() && is_repeated();
            let is_needless = match firing.state {
                DeliveryState::Pending => is_silent(),
                DeliveryState::Refused => is_silent() || is_over && (is_accepted || firing.is_heard()),
                DeliveryState::Sending | DeliveryState::Suppressed | DeliveryState::Accepted => false,
            };
            let firing = if is_needless { firing.suppressed(at) } else { firing };
            let recovery = recovery.or_else(|| (is_over && is_told(&firing)).then(|| self.delivery(id)));
            let recovery = if is_told(&firing) { recovery } else { recovery.map(|recovery| recovery.suppressed(at)) };
            (id, Recipient { receiver, firing, recovery })
        });
        Self { recipients: recipients.collect(), ..self }
    }

    // --- [NOTIFICATIONS]

    fn delivery(&self, receiver: Uuid) -> Delivery {
        let notice = Notice { severity: self.severity, evidence: self.evidence.clone() };
        Delivery { id: identifier(&(self.id, receiver, self.is_open())), queued: self.through, at: self.through, notice: Some(notice), .. }
    }

    pub(super) fn notification(&self, recipient: &Recipient) -> Option<Notification> {
        let Delivery { id, queued, notice, .. } = recipient.owed()?;
        let firing = recipient.firing.notice.is_some();
        let since = if firing { self.opened } else { *queued };
        Some(Notification { delivery: *id, occurrence: self.id, alert: self.alert.clone(), firing, since, through: *queued, notice: notice.clone()? })
    }

    fn silenced(&self, silences: &[Silence]) -> Option<Timestamp> { silences.iter().filter(|silence| silence.covers(self)).map(|silence| silence.until).max() }
}

// --- [OBSERVATIONS]

impl MonitoringStore {
    pub async fn observe<Evidence: Serialize>(&self, definition: &str, evaluation: &Evaluation<Evidence>, through: Timestamp, receivers: &[Receiver]) -> Result<(), StoreError> {
        let evaluation = evaluation.encode().map_err(|source| sqlx::Error::Encode(source.into()))?;
        let (Evaluation { alerts, coverage, .. }, until) = (&evaluation, UnixNanos::from(through));
        let mut transaction = self.begin().await?;
        let accepted = sqlx::query_scalar::<_, Json<Vec<Series>>>(
            "
            INSERT INTO monitoring_evaluation (definition, through, continued) VALUES (?1, ?2, ?3)
            ON CONFLICT (definition) DO UPDATE SET through = excluded.through, continued = excluded.continued WHERE excluded.through > through OR (excluded.through = through AND continued)
            RETURNING series
            ",
        );
        let accepted = accepted.bind(definition).bind(until).bind(!matches!(coverage, Coverage::Except(_))).fetch_optional(&mut *transaction).await?;
        let Some(Json(known)) = accepted else { return Ok(transaction.rollback().await?) };
        let stored = sqlx::query_scalar(
            "
            SELECT record FROM monitoring_occurrence
            WHERE definition = ?1 AND open AND (?3 AND through < ?2 OR (rule, subject) IN (SELECT value ->> 'rule', value -> 'subject' FROM json_each(?4)))
            UNION ALL SELECT record FROM monitoring_occurrence WHERE NOT open AND occurrence IN (SELECT value FROM json_each(?5))
            ",
        );
        let began = alerts.iter().filter_map(|alert| Some(AlertIdentity::new(definition, alert).occurrence(alert.since?))).collect::<Vec<_>>();
        let stored = stored.bind(definition).bind(until).bind(*coverage != Coverage::Continued).bind(Json(alerts)).bind(Json(began)).fetch_all(&mut *transaction).await?;
        self.save(&mut transaction, evaluation.applied(definition, contents(stored), receivers, through), through).await?;
        let kept = known.into_iter().filter(|series| evaluation.default_state(&series.rule, &series.subject) != Some(AlertState::Clear));
        remember(&mut *transaction, definition, kept.chain(alerts.iter().map(|alert| Series::new(&alert.rule, &alert.subject, &alert.evidence)))).await?;
        expire(&mut *transaction, through).await?;
        Ok(transaction.commit().await?)
    }

    pub(super) async fn save(&self, connection: &mut SqliteConnection, occurrences: impl IntoIterator<Item = Occurrence>, at: Timestamp) -> Result<Vec<Occurrence>, StoreError> {
        #[derive(Serialize)]
        struct Row {
            opened: UnixNanos,
            through: UnixNanos,
            transition: Uuid,
            queue: BTreeMap<Uuid, [UnixNanos; 3]>,
            record: Occurrence,
        }

        let silences = silences(&mut *connection).await?;
        let occurrences = occurrences.into_iter().sorted_by(|one, other| (&one.alert, one.opened, one.id).cmp(&(&other.alert, other.opened, other.id))).collect::<Vec<_>>();
        let reviewed = occurrences
            .chunk_by(|one, other| one.alert == other.alert)
            .flat_map(|same| same.iter().enumerate().map(|(place, occurrence)| occurrence.clone().reviewed(&silences, same.get(..place).unwrap_or_default(), at)).collect::<Vec<_>>());
        let rows = reviewed.map(|record| {
            let silenced = record.silenced(&silences);
            let times = |recipient: &Recipient| {
                let Delivery { queued, at, .. } = recipient.owed()?;
                Some([*queued, silenced.filter(|_| recipient.firing.notice.is_some()).unwrap_or(*queued), *at].map(UnixNanos::from))
            };
            let queue = record.recipients.iter().filter_map(|(id, recipient)| Some((*id, times(recipient)?))).collect();
            Row { opened: record.opened.into(), through: record.through.into(), transition: record.transition(), queue, record }
        });
        let rows = rows.collect::<Vec<_>>();
        let save = sqlx::query(
            "
            INSERT INTO monitoring_occurrence (occurrence, opened, through, transition, delay, record)
            SELECT value ->> '$.record.occurrence', value ->> 'opened', value ->> 'through', value ->> 'transition', ?2, value -> 'record' FROM json_each(?1) WHERE TRUE
            ON CONFLICT (occurrence) DO UPDATE SET opened = excluded.opened, through = excluded.through, transition = excluded.transition, record = excluded.record;
            DELETE FROM monitoring_queue WHERE occurrence IN (SELECT value ->> '$.record.occurrence' FROM json_each(?1));
            INSERT INTO monitoring_queue (occurrence, receiver, permitted, due)
            SELECT occurrence, receiver, permitted, max(permitted, at) FROM (
                SELECT occurrence, next.key AS receiver, max(min(next.value ->> 0, 0x7FFFFFFFFFFFFFFF - delay) + delay, next.value ->> 1) AS permitted, next.value ->> 2 AS at
                FROM json_each(?1) AS saved JOIN monitoring_occurrence ON occurrence = saved.value ->> '$.record.occurrence' CROSS JOIN json_each(saved.value, '$.queue') AS next
            );
            ",
        );
        save.bind(Json(&rows)).bind(i64::try_from(self.peer_delay.as_nanos()).unwrap_or(i64::MAX)).execute(connection).await?;
        Ok(rows.into_iter().map(|row| row.record).collect())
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

    pub async fn unaccepted(&self, receivers: &[Receiver], within: Duration, now: Timestamp) -> Result<Vec<Occurrence>, StoreError> {
        let waiting = sqlx::query_scalar(
            "
            SELECT record FROM monitoring_occurrence WHERE occurrence IN (
                SELECT occurrence FROM monitoring_queue WHERE receiver IN (SELECT value FROM json_each(?1)) AND permitted <= ?2
            ) ORDER BY opened, occurrence
            ",
        );
        let waiting = waiting.bind(Json(receivers.iter().map(|receiver| receiver.id).collect::<Vec<_>>())).bind(UnixNanos::from(now.saturating_sub(within).unwrap_or(Timestamp::MIN)));
        let is_unaccepted = |occurrence: &Occurrence| {
            let mut deliveries = occurrence.recipients.values().flat_map(Recipient::deliveries);
            occurrence.acknowledged.is_none() && deliveries.all(|delivery| delivery.state != DeliveryState::Accepted)
        };
        Ok(contents(waiting.fetch_all(&self.database.reader().await?).await?).into_iter().filter(is_unaccepted).collect())
    }

    // --- [OPERATORS]

    pub async fn acknowledge_alert(&self, occurrence: Uuid, now: Timestamp) -> Result<Option<Occurrence>, StoreError> {
        let mut transaction = self.begin().await?;
        let named = sqlx::query_scalar::<_, Json<Occurrence>>("SELECT record FROM monitoring_occurrence WHERE occurrence = ? AND open");
        let named = named.bind(occurrence.to_string()).fetch_optional(&mut *transaction).await?;
        let acknowledged = named.map(|Json(open)| Occurrence { acknowledged: open.acknowledged.or(Some(now)), ..open });
        let acknowledged = self.save(&mut transaction, acknowledged, now).await?.pop();
        transaction.commit().await?;
        Ok(acknowledged)
    }

    pub async fn silence(&self, silence: &Silence) -> Result<(), StoreError> {
        let mut transaction = self.begin().await?;
        self.enforce(&mut transaction, silence).await?;
        Ok(transaction.commit().await?)
    }

    pub(super) async fn enforce(&self, connection: &mut SqliteConnection, silence: &Silence) -> Result<(), StoreError> {
        let save = sqlx::query("INSERT OR IGNORE INTO monitoring_silence (record, until) VALUES (?, ?)");
        save.bind(Json(silence)).bind(UnixNanos::from(silence.until)).execute(&mut *connection).await?;
        let covered = queued(&mut *connection).await?.into_iter().filter(|occurrence| silence.covers(occurrence));
        self.save(connection, covered, silence.created).await.map(drop)
    }
}

async fn queued(connection: impl SqliteExecutor<'_>) -> Result<Vec<Occurrence>, StoreError> {
    let queued = sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE occurrence IN (SELECT occurrence FROM monitoring_queue) ORDER BY opened, occurrence");
    Ok(contents(queued.fetch_all(connection).await?))
}

pub(super) async fn silences(connection: impl SqliteExecutor<'_>) -> Result<Vec<Silence>, StoreError> {
    Ok(contents(sqlx::query_scalar("SELECT record FROM monitoring_silence ORDER BY until, record").fetch_all(connection).await?))
}
