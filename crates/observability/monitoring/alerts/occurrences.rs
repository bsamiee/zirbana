use core::cmp::{Reverse, minmax_by_key};
use core::{fmt, num::NonZero, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::{Json, Text};
use sqlx_sqlite::{SqliteConnection, SqliteExecutor};
use uuid::Uuid;
use zirbana_telemetry::storage::{StoreError, UnixNanos};

use super::deliveries::{Delivery, DeliveryState, Recipient};
use super::receivers::{Notice, Notification, Receiver, Route};
use super::{Alert, AlertIdentity, AlertState, Coverage, Evaluation, Severity, labels, lies_within};
use crate::storage::{MonitoringStore, contents};
use crate::thresholds::series::{observed_series, remember};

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
    pub recipients: Vec<Recipient>,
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

pub(super) struct Attempt {
    pub(super) former: Delivery,
    pub(super) notification: Notification,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [IDENTITY]

pub(super) fn identifier(parts: &impl Serialize) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_OID, json!(parts).to_string().as_bytes()) }

impl AlertIdentity {
    fn occurrence(&self, opened: Timestamp) -> Uuid { identifier(&(self, opened.as_nanosecond().to_string())) }
}

impl Occurrence {
    pub(super) fn transition(&self) -> Uuid {
        let progress = |delivery: &Delivery| (delivery.id, delivery.completed_parts, delivery.in_doubt, <&str>::from(&delivery.state));
        identifier(&(self.id, self.severity, self.is_open(), self.acknowledged, self.deliveries().map(progress).collect::<Vec<_>>()))
    }
}

// --- [EVALUATION]

impl Evaluation<Value> {
    fn applied(&self, definition: &str, open: &[Occurrence], recovered: &BTreeSet<Uuid>, receivers: &[Receiver], through: Timestamp) -> Vec<Occurrence> {
        let alerts = self.alerts.iter().rev().map(|alert| ((&alert.rule, &alert.subject), alert)).collect::<BTreeMap<_, _>>();
        let told = open.iter().flat_map(|occurrence| occurrence.recipients.iter().map(move |recipient| (&occurrence.alert, &recipient.route))).collect::<BTreeSet<_>>();
        let addressed = |occurrence: Occurrence| {
            let owed = receivers.iter().filter(|receiver| receiver.minimum <= occurrence.severity && !told.contains(&(&occurrence.alert, &receiver.route)));
            let added = owed.map(|receiver| Recipient::new(occurrence.id, receiver.route.clone(), occurrence.notice())).collect::<Vec<_>>();
            Occurrence { recipients: [occurrence.recipients, added].concat(), ..occurrence }
        };
        let continued = open.iter().filter(|occurrence| occurrence.through < through).filter_map(|occurrence| {
            let AlertIdentity { rule, subject, .. } = &occurrence.alert;
            let least = if self.rules.contains(rule) && self.coverage.is_unread(subject) { AlertState::Undetermined } else { AlertState::Clear };
            let next = match (alerts.get(&(rule, subject)), &self.coverage) {
                (Some(alert), _) => Occurrence { severity: alert.severity, state: alert.state.max(least), through, evidence: alert.evidence.clone(), ..occurrence.clone() },
                (None, Coverage::Except(_)) => Occurrence { state: least, through, ..occurrence.clone() },
                (None, Coverage::Continued) => return None,
            };
            Some(if next.state == AlertState::Firing { addressed(next) } else { next })
        });
        let known = open.iter().map(|occurrence| (&occurrence.alert.rule, &occurrence.alert.subject)).collect::<BTreeSet<_>>();
        let opened = alerts.iter().filter(|(identity, alert)| alert.state == AlertState::Firing && !known.contains(*identity));
        continued.chain(opened.map(|(_, alert)| addressed(Occurrence::open(definition, alert, recovered, through)))).collect()
    }
}

impl Occurrence {
    #[must_use]
    pub fn is_open(&self) -> bool { self.state != AlertState::Clear }

    fn open(definition: &str, Alert { rule, subject, severity, since, evidence, .. }: &Alert<Value>, recovered: &BTreeSet<Uuid>, through: Timestamp) -> Self {
        let alert = AlertIdentity { definition: definition.to_owned(), rule: rule.clone(), subject: subject.clone() };
        let began = since.filter(|since| *since < through).map(|since| (alert.occurrence(since), since)).filter(|(id, _)| !recovered.contains(id));
        let (id, opened) = began.unwrap_or_else(|| (alert.occurrence(through), through));
        Self { id, alert, severity: *severity, state: AlertState::Firing, opened, through, acknowledged: None, evidence: evidence.clone(), recipients: Vec::new() }
    }

    fn notice(&self) -> Notice { Notice { severity: self.severity, through: self.through, evidence: self.evidence.clone() } }

    pub(super) fn merged(self, other: Self) -> Self {
        let position = |occurrence: &Self| ((!occurrence.is_open()).then_some(Reverse(occurrence.through)), occurrence.through);
        let [former, current] = minmax_by_key(self, other, position);
        let recipients = former.recipients.into_iter().merge_join_by(current.recipients, |one, other| one.route.cmp(&other.route)).map(|pair| pair.reduce(Recipient::merged));
        Self { acknowledged: former.acknowledged.into_iter().chain(current.acknowledged).min(), recipients: recipients.collect(), ..current }
    }
}

// --- [NOTIFICATIONS]

impl Silence {
    pub(super) fn id(&self) -> Uuid { identifier(self) }

    fn covers(&self, Occurrence { alert, state, through, .. }: &Occurrence) -> bool {
        lies_within(&alert.definition, &self.definition)
            && self.rule.as_ref().is_none_or(|rule| *rule == alert.rule)
            && self.subject.iter().all(|(label, value)| alert.subject.get(label) == Some(value))
            && (*state != AlertState::Clear || self.created <= *through)
    }
}

impl Occurrence {
    pub(super) fn deliveries(&self) -> impl Iterator<Item = &Delivery> { self.recipients.iter().flat_map(Recipient::deliveries).map(|(_, delivery)| delivery) }

    fn silenced(&self, silences: &[Silence]) -> Option<Timestamp> { silences.iter().filter(|silence| silence.covers(self)).map(|silence| silence.until).max() }

    pub(super) fn reviewed(self, silences: &[Silence], elders: &[Self], at: Timestamp) -> Self {
        let (id, notice, is_over) = (self.id, self.notice(), !self.is_open());
        let is_muted = self.acknowledged.is_some() || is_over && self.silenced(silences) > Some(self.through);
        let is_accepted = self.recipients.iter().any(|recipient| recipient.firing.is_accepted());
        let is_told = |firing: &Delivery| firing.is_heard() || !firing.is_settled();
        let recipients = self.recipients.into_iter().sorted_by(|one, other| one.route.cmp(&other.route)).map(|Recipient { route, firing, recovery }| {
            let is_repeated = || !firing.is_heard() && elders.iter().flat_map(|elder| &elder.recipients).any(|elder| elder.route == route && is_told(&elder.firing));
            let is_needless = match firing.state {
                DeliveryState::Pending { .. } => is_muted || is_repeated(),
                DeliveryState::Refused { .. } => is_muted || is_repeated() || is_over && (is_accepted || firing.is_heard()),
                DeliveryState::Sending { .. } | DeliveryState::Suppressed { .. } | DeliveryState::Accepted { .. } => false,
            };
            let firing = if is_needless { firing.suppressed(at) } else { firing };
            let recovery = match recovery {
                Some(recovery) if is_told(&firing) || recovery.is_settled() => Some(recovery),
                Some(recovery) => Some(recovery.suppressed(at)),
                None => (is_over && is_told(&firing)).then(|| Delivery::new(id, &route, false, notice.clone())),
            };
            Recipient { route, firing, recovery }
        });
        Self { recipients: recipients.collect(), ..self }
    }

    fn permitted(&self, (is_firing, delivery): (bool, &Delivery), silences: &[Silence], delay: Duration) -> Timestamp {
        let turn = delivery.queued.saturating_add(delay).unwrap_or(Timestamp::MAX);
        self.silenced(silences).filter(|_| is_firing).map_or(turn, |end| end.max(turn))
    }

    pub(super) fn due(&self, recipient: &Recipient, silences: &[Silence], delay: Duration) -> Option<Timestamp> {
        let next @ (_, delivery) = recipient.next()?;
        Some(self.permitted(next, silences, delay).max(delivery.state.at()))
    }

    pub(super) fn attempt(&self, recipient: &Recipient) -> Option<Attempt> {
        let (firing, delivery) = recipient.next()?;
        let notice = delivery.state.notice()?.clone();
        let since = if firing { self.opened } else { notice.through };
        let notification = Notification { delivery: delivery.id, occurrence: self.id, alert: self.alert.clone(), firing, since, notice };
        Some(Attempt { former: delivery.clone(), notification })
    }

    pub(super) fn with(self, next: &Delivery) -> Self {
        let placed = |delivery: Delivery| if delivery.id == next.id { next.clone() } else { delivery };
        let recipients = self.recipients.into_iter().map(|Recipient { route, firing, recovery }| Recipient { route, firing: placed(firing), recovery: recovery.map(placed) });
        Self { recipients: recipients.collect(), ..self }
    }

    fn is_unaccepted(&self, routes: &BTreeSet<&Route>, silences: &[Silence], delay: Duration, within: Duration, now: Timestamp) -> bool {
        let is_late = |next: (bool, &Delivery)| self.permitted(next, silences, delay).saturating_add(within).is_ok_and(|deadline| deadline <= now);
        let is_waiting = |recipient: &Recipient| routes.contains(&recipient.route) && recipient.next().is_some_and(is_late);
        self.acknowledged.is_none() && !self.deliveries().any(Delivery::is_accepted) && self.recipients.iter().any(is_waiting)
    }
}

// --- [OBSERVATIONS]

impl MonitoringStore {
    pub async fn observe<Evidence: Serialize>(
        &self,
        definition: &str,
        Evaluation { rules, alerts, coverage }: &Evaluation<Evidence>,
        through: Timestamp,
        receivers: &[Receiver],
    ) -> Result<(), StoreError> {
        let encoded = alerts.iter().filter(|alert| rules.contains(&alert.rule)).map(|Alert { rule, subject, state, severity, since, evidence }| {
            let evidence = serde_json::to_value(evidence).map_err(|source| sqlx::Error::Encode(source.into()))?;
            Ok::<_, StoreError>(Alert { rule: rule.clone(), subject: subject.clone(), state: *state, severity: *severity, since: *since, evidence })
        });
        let evaluation = Evaluation { rules: rules.clone(), alerts: encoded.collect::<Result<_, _>>()?, coverage: coverage.clone() };
        self.apply(definition, &evaluation, through, receivers).await
    }

    async fn apply(&self, definition: &str, evaluation: &Evaluation<Value>, through: Timestamp, receivers: &[Receiver]) -> Result<(), StoreError> {
        let Evaluation { rules, alerts, coverage } = evaluation;
        let is_complete = *coverage != Coverage::Continued;
        let mut transaction = self.begin().await?;
        let accepted = sqlx::query(
            "
            INSERT INTO monitoring_evaluation (definition, through, continued) VALUES (?1, ?2, ?3)
            ON CONFLICT (definition) DO UPDATE SET through = excluded.through, continued = excluded.continued WHERE excluded.through > through OR (excluded.through = through AND continued)
            ",
        );
        if accepted.bind(definition).bind(UnixNanos::from(through)).bind(!is_complete).execute(&mut *transaction).await?.rows_affected() == 0 {
            return Ok(transaction.rollback().await?);
        }
        let open = sqlx::query_scalar(
            "
            SELECT record FROM monitoring_occurrence
            WHERE definition = ?1 AND open AND (?3 AND through < ?2 OR (rule, subject) IN (SELECT value ->> 0, value -> 1 FROM json_each(?4)))
            ORDER BY opened, occurrence
            ",
        );
        let reported = alerts.iter().map(|alert| (&alert.rule, &alert.subject)).collect::<Vec<_>>();
        let open = contents::<Occurrence>(open.bind(definition).bind(UnixNanos::from(through)).bind(is_complete).bind(Json(reported)).fetch_all(&mut *transaction).await?);
        let recovered = recovered(&mut *transaction, definition, alerts).await?;
        self.save(&mut transaction, evaluation.applied(definition, &open, &recovered, receivers, through), through).await?;
        remember(&mut *transaction, definition, &observed_series(alerts), through).await?;
        if is_complete {
            let stale = sqlx::query_as::<_, (String, Json<BTreeMap<String, String>>)>("SELECT rule, subject FROM monitoring_series WHERE definition = ?1 AND through < ?2");
            let stale = stale.bind(definition).bind(UnixNanos::from(through)).fetch_all(&mut *transaction).await?;
            let gone = stale.into_iter().filter(|(rule, Json(subject))| !(rules.contains(rule) && coverage.is_unread(subject))).collect::<Vec<_>>();
            let forget = sqlx::query("DELETE FROM monitoring_series WHERE definition = ?1 AND (rule, subject) IN (SELECT value ->> 0, value -> 1 FROM json_each(?2))");
            forget.bind(definition).bind(Json(gone)).execute(&mut *transaction).await?;
        }
        let expire = sqlx::query(
            "
            DELETE FROM monitoring_occurrence
            WHERE NOT open AND through < ?1 - (SELECT age FROM retention WHERE subject = 'alerts') AND occurrence NOT IN (SELECT occurrence FROM monitoring_queue);
            DELETE FROM monitoring_silence WHERE until < ?1 - (SELECT age FROM retention WHERE subject = 'alerts');
            ",
        );
        expire.bind(UnixNanos::from(through)).execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }

    pub(super) async fn save(&self, connection: &mut SqliteConnection, occurrences: impl IntoIterator<Item = Occurrence>, at: Timestamp) -> Result<Vec<Occurrence>, StoreError> {
        #[derive(Serialize)]
        struct Row {
            occurrence: Uuid,
            opened: UnixNanos,
            through: UnixNanos,
            transition: Uuid,
            queue: Vec<(Route, UnixNanos)>,
            record: Occurrence,
        }

        let silences = silences(&mut *connection).await?;
        let rows = occurrences.into_iter().map(|occurrence| {
            let record = occurrence.reviewed(&silences, &[], at);
            let queue = record.recipients.iter().filter_map(|recipient| Some((recipient.route.clone(), record.due(recipient, &silences, self.peer_delay)?.into())));
            Row { occurrence: record.id, opened: record.opened.into(), through: record.through.into(), transition: record.transition(), queue: queue.collect(), record }
        });
        let rows = rows.collect::<Vec<_>>();
        let save = sqlx::query(
            "
            INSERT INTO monitoring_occurrence (occurrence, opened, through, transition, record)
            SELECT value ->> 'occurrence', value ->> 'opened', value ->> 'through', value ->> 'transition', value -> 'record' FROM json_each(?1) WHERE TRUE
            ON CONFLICT (occurrence) DO UPDATE SET opened = excluded.opened, through = excluded.through, transition = excluded.transition, record = excluded.record;
            DELETE FROM monitoring_queue WHERE occurrence IN (SELECT value ->> 'occurrence' FROM json_each(?1));
            INSERT INTO monitoring_queue (occurrence, receiver, endpoint, due)
            SELECT entry.value ->> 'occurrence', queued.value ->> '$[0].receiver', queued.value ->> '$[0].endpointId', queued.value ->> 1
            FROM json_each(?1) AS entry CROSS JOIN json_each(entry.value, '$.queue') AS queued;
            ",
        );
        save.bind(Json(&rows)).execute(connection).await?;
        Ok(rows.into_iter().map(|row| row.record).collect())
    }

    // --- [DEFINITIONS]

    pub async fn retain_definitions(&self, parent: &str, kept: &BTreeSet<String>, through: Timestamp) -> Result<(), StoreError> {
        let retired = sqlx::query_scalar::<_, String>(
            "
            SELECT definition FROM (SELECT definition FROM monitoring_series UNION SELECT definition FROM monitoring_occurrence WHERE open)
            WHERE substr(definition || '/', 1, length(?1) + 1) = ?1 || '/' AND NOT EXISTS (SELECT 1 FROM json_each(?2) WHERE substr(definition || '/', 1, length(value) + 1) = value || '/')
            ",
        );
        for definition in retired.bind(parent).bind(Json(kept)).fetch_all(&self.database.reader().await?).await? {
            self.apply(&definition, &Evaluation::default(), through, &[]).await?;
        }
        Ok(())
    }

    pub async fn end_subject(&self, definition: &str, subject: &BTreeMap<String, String>, through: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.begin().await?;
        let named = sqlx::query_scalar(
            "
            SELECT record FROM monitoring_occurrence
            WHERE definition = ?1 AND open AND NOT EXISTS (SELECT 1 FROM monitoring_evaluation WHERE definition = ?1 AND through > ?3)
                AND NOT EXISTS (SELECT key, value FROM json_each(?2) EXCEPT SELECT key, value FROM json_each(subject))
            ",
        );
        let named = contents::<Occurrence>(named.bind(definition).bind(Json(subject)).bind(UnixNanos::from(through)).fetch_all(&mut *transaction).await?);
        self.save(&mut transaction, named.into_iter().map(|occurrence| Occurrence { state: AlertState::Clear, through, ..occurrence }), through).await?;
        let forget = sqlx::query(
            "
            DELETE FROM monitoring_series
            WHERE definition = ?1 AND NOT EXISTS (SELECT 1 FROM monitoring_evaluation WHERE definition = ?1 AND through > ?3)
                AND NOT EXISTS (SELECT key, value FROM json_each(?2) EXCEPT SELECT key, value FROM json_each(subject))
            ",
        );
        forget.bind(definition).bind(Json(subject)).bind(UnixNanos::from(through)).execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }

    // --- [HISTORY]

    pub async fn retain_alerts(&self, age: Duration) -> Result<(), StoreError> { self.database.retain("alerts", age).await }

    pub async fn history(&self, active: bool, since: Option<Timestamp>, limit: NonZero<u32>, now: Timestamp) -> Result<History, StoreError> {
        let mut snapshot = self.database.reader().await?.begin().await?;
        let alerts = sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE (NOT ?1 OR open) AND (?2 IS NULL OR through >= ?2) ORDER BY through DESC, occurrence LIMIT ?3");
        let alerts = contents(alerts.bind(active).bind(since.map(UnixNanos::from)).bind(limit.get()).fetch_all(&mut *snapshot).await?);
        Ok(History { alerts, silences: silences(&mut *snapshot).await?.into_iter().filter(|silence| silence.until > now).collect() })
    }

    pub async fn unaccepted(&self, receivers: &[Receiver], within: Duration, now: Timestamp) -> Result<Vec<Occurrence>, StoreError> {
        let routes = receivers.iter().map(|receiver| &receiver.route).collect::<BTreeSet<_>>();
        let mut snapshot = self.database.reader().await?.begin().await?;
        let queued = sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE occurrence IN (SELECT occurrence FROM monitoring_queue) ORDER BY opened, occurrence");
        let (queued, silences) = (contents::<Occurrence>(queued.fetch_all(&mut *snapshot).await?), silences(&mut *snapshot).await?);
        Ok(queued.into_iter().filter(|occurrence| occurrence.is_unaccepted(&routes, &silences, self.peer_delay, within, now)).collect())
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

    pub async fn silence(&self, silence: &Silence) -> Result<(), StoreError> { save_silences(self.database.writer().await?, slice::from_ref(silence)).await }
}

pub(super) async fn silences(connection: impl SqliteExecutor<'_>) -> Result<Vec<Silence>, StoreError> {
    Ok(contents(sqlx::query_scalar("SELECT record FROM monitoring_silence ORDER BY until, silence").fetch_all(connection).await?))
}

pub(super) async fn save_silences(connection: impl SqliteExecutor<'_>, silences: &[Silence]) -> Result<(), StoreError> {
    let rows = silences.iter().map(|silence| (silence.id(), UnixNanos::from(silence.until), silence)).collect::<Vec<_>>();
    let save = sqlx::query("INSERT INTO monitoring_silence (silence, until, record) SELECT value ->> 0, value ->> 1, value -> 2 FROM json_each(?) WHERE TRUE ON CONFLICT DO NOTHING");
    save.bind(Json(rows)).execute(connection).await?;
    Ok(())
}

async fn recovered(connection: impl SqliteExecutor<'_>, definition: &str, alerts: &[Alert<Value>]) -> Result<BTreeSet<Uuid>, StoreError> {
    let began = alerts.iter().filter(|alert| alert.state == AlertState::Firing).filter_map(|Alert { rule, subject, since, .. }| {
        let identity = AlertIdentity { definition: definition.to_owned(), rule: rule.clone(), subject: subject.clone() };
        Some(identity.occurrence((*since)?))
    });
    let recovered = sqlx::query_scalar::<_, Text<Uuid>>("SELECT occurrence FROM monitoring_occurrence WHERE NOT open AND occurrence IN (SELECT value FROM json_each(?))");
    let recovered = recovered.bind(Json(began.collect::<Vec<_>>())).fetch_all(connection).await?;
    Ok(recovered.into_iter().map(|Text(id)| id).collect())
}
