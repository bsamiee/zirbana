use core::{fmt, iter, num::NonZero, time::Duration};
use std::collections::BTreeMap;

use itertools::{Itertools, chain};
use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx_sqlite::{SqliteConnection, SqliteExecutor};
use uuid::Uuid;
use zirbana_telemetry::signals::{log_record, resource_logs, text};
use zirbana_telemetry::storage::{BatchFilter, Query, StoreError, UnixNanos};
use zirbana_telemetry::{Batch, ServiceIdentity, Signal, TelemetryStore};

use super::occurrences::{Occurrence, Silence, identifier, save_silences, silences};
use super::{Severity, labels, lies_within};
use crate::objectives::checks::{Source, StoredCheck, checked_days, checks, save_checks};
use crate::probes::ProbeIdentity;
use crate::storage::{MonitoringStore, contents};
use crate::thresholds::series::{Series, remember};

// --- [VALUES] --------------------------------------------------------------------------

const EVENT: &str = "alert.state";
const RECORD: &str = "alert.record";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Peers<'monitor> {
    pub telemetry: &'monitor TelemetryStore,
    pub origin: ServiceIdentity,
    pub destinations: &'monitor [&'monitor str],
    pub definitions: &'monitor [&'monitor str],
    pub probes: &'monitor [ProbeIdentity<'monitor>],
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Record {
    Occurrence(Occurrence),
    Silence(Silence),
    Series { definition: String, through: Timestamp, series: Vec<Series> },
    Checks { probe: BTreeMap<String, String>, day: Timestamp, checks: Vec<StoredCheck> },
}

impl Record {
    fn subject(&self) -> Uuid {
        match self {
            Self::Occurrence(occurrence) => occurrence.id,
            Self::Silence(_) | Self::Series { .. } | Self::Checks { .. } => self.transition(),
        }
    }

    fn transition(&self) -> Uuid {
        match self {
            Self::Occurrence(occurrence) => occurrence.transition(),
            Self::Silence(silence) => silence.id(),
            Self::Series { definition, series, .. } => identifier(&(definition, series.iter().map(Series::identity).collect::<Vec<_>>())),
            Self::Checks { probe, day, .. } => identifier(&(probe, day)),
        }
    }

    fn told(&self) -> (Uuid, Uuid) { (self.subject(), self.transition()) }

    fn encode(&self, at: Timestamp) -> serde_json::Result<LogRecord> {
        let severity = match self {
            Self::Occurrence(occurrence) if occurrence.is_open() && occurrence.acknowledged.is_none() => match occurrence.severity {
                Severity::Info => SeverityNumber::Info,
                Severity::Warning => SeverityNumber::Warn,
                Severity::Error => SeverityNumber::Error,
                Severity::Critical => SeverityNumber::Fatal,
            },
            Self::Occurrence(_) | Self::Silence(_) | Self::Series { .. } | Self::Checks { .. } => SeverityNumber::Info,
        };
        let attributes = match self {
            Self::Occurrence(Occurrence { id, alert, severity, .. }) => vec![
                KeyValue::new("alert.occurrence", id.to_string()),
                KeyValue::new("alert.definition", alert.definition.clone()),
                KeyValue::new("alert.rule", alert.rule.clone()),
                KeyValue::new("alert.severity", severity.to_string()),
            ],
            Self::Silence(Silence { definition, .. }) | Self::Series { definition, .. } => vec![KeyValue::new("alert.definition", definition.clone())],
            Self::Checks { .. } => Vec::new(),
        };
        let record = KeyValue::new(RECORD, serde_json::to_string(self)?);
        Ok(log_record(at, severity, EVENT, self.to_string(), attributes.into_iter().chain([record])))
    }

    fn decode(record: &LogRecord) -> Option<serde_json::Result<Self>> {
        let encoded = text(&record.attributes, RECORD).filter(|_| record.event_name == EVENT)?;
        Some(Self::deserialize(&mut serde_json::Deserializer::from_str(encoded)))
    }
}

impl fmt::Display for Record {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Occurrence(Occurrence { alert, severity, state, opened, recipients, .. }) => {
                write!(out, "{severity} alert {alert} · {state} · opened {opened}")?;
                recipients
                    .iter()
                    .flat_map(|recipient| recipient.deliveries().map(move |delivery| (&recipient.route.receiver, delivery)))
                    .try_for_each(|(receiver, (firing, delivery))| write!(out, " · {} {receiver} {}", if firing { "firing" } else { "recovery" }, delivery.state))
            }
            Self::Silence(silence) => write!(out, "{silence}"),
            Self::Series { definition, series, .. } => write!(out, "{} series known to the absence rules of {definition}", series.len()),
            Self::Checks { probe, day, checks } => write!(out, "{} checks of the day from {day}{}", checks.len(), labels(probe)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn exchange(&self, peers: &Peers<'_>, now: Timestamp) -> Result<(), StoreError> {
        self.merge(peers, now).await?;
        self.publish(peers, now).await
    }

    // --- [WRITING]

    async fn publish(&self, Peers { telemetry, origin, destinations, probes, .. }: &Peers<'_>, now: Timestamp) -> Result<(), StoreError> {
        const DAY: Duration = Duration::from_hours(24);
        let kept = telemetry.retention().await?.get(&Signal::Logs).map_or(DAY, |limits| DAY.min(limits.age / 2));
        let mut transaction = self.begin().await?;
        let records = unpublished(&mut transaction, probes, now.saturating_sub(kept).unwrap_or(Timestamp::MIN), now).await?;
        transaction.commit().await?;
        for record in records {
            let log = record.encode(now).map_err(|source| sqlx::Error::Encode(source.into()))?;
            let batch = iter::once(resource_logs(origin.attributes(), vec![log])).collect::<Batch>();
            match telemetry.record(&batch, now, Some(record.transition()), destinations).await {
                Err(error @ StoreError::Oversized { .. }) => tracing::warn!(%error, %record, "alert state is too large for the history"),
                stored => stored.map(drop)?,
            }
            mark_published(self.database.writer().await?, &[record.told()], now).await?;
        }
        Ok(())
    }

    // --- [READING]

    async fn merge(&self, Peers { telemetry, origin, definitions, probes, .. }: &Peers<'_>, now: Timestamp) -> Result<(), StoreError> {
        let store = telemetry.identity().await?.to_string();
        let position = sqlx::query_scalar::<_, i64>("SELECT position FROM monitoring_exchange WHERE store = ?");
        let position = position.bind(&store).fetch_optional(&self.database.reader().await?).await?.unwrap_or(0);
        let states = BatchFilter { signal: Some(Signal::Logs), event: Some(EVENT.to_owned()), ..BatchFilter::default() };
        let ServiceIdentity { namespace, environment, name, .. } = origin.clone();
        let query = Query { origin: ServiceIdentity { namespace, environment, name, ..ServiceIdentity::default() }, after: Some(position), limit: Some(NonZero::<u32>::MAX), ..Query::from(states) };
        let page = telemetry.read(&query, now).await?;
        let records = page.records.iter().flat_map(|stored| stored.batch.log_records()).filter_map(|(_, log)| Record::decode(log));
        let records = records.filter_map(|read| read.inspect_err(|error| tracing::warn!(%error, "alert state of the history is unreadable")).ok()).collect::<Vec<_>>();
        let is_concerned = |definition: &str| definitions.iter().any(|parent| lies_within(definition, parent));
        let mut transaction = self.begin().await?;
        let told = records.iter().filter(|record| !matches!(record, Record::Checks { .. })).map(Record::told).collect::<Vec<_>>();
        let (mut received, mut quiet) = (Vec::new(), Vec::new());
        for record in records {
            match record {
                Record::Occurrence(occurrence) => received.extend(Some(occurrence).filter(|occurrence| is_concerned(&occurrence.alert.definition))),
                Record::Silence(silence) => quiet.push(silence),
                Record::Series { definition, through, series } if is_concerned(&definition) => remember(&mut *transaction, &definition, &series, through).await?,
                Record::Series { .. } => {}
                Record::Checks { probe, checks, .. } => {
                    let location = probe.get("location").map_or_default(String::as_str);
                    for own in probes.iter().filter(|own| BTreeMap::from(ProbeIdentity { location, ..**own }) == probe) {
                        save_checks(&mut *transaction, *own, &checks, if own.location == location { Source::Returned } else { Source::Peer }).await?;
                    }
                }
            }
        }
        save_silences(&mut *transaction, &quiet).await?;
        let received = received.into_iter().into_grouping_map_by(|occurrence| occurrence.id).reduce(|known, _, more| known.merged(more));
        let stored = sqlx::query_scalar("SELECT record FROM monitoring_occurrence WHERE occurrence IN (SELECT value FROM json_each(?))");
        let stored = contents::<Occurrence>(stored.bind(Json(received.keys().collect::<Vec<_>>())).fetch_all(&mut *transaction).await?);
        let known = stored.iter().map(|occurrence| (occurrence.id, occurrence)).collect::<BTreeMap<_, _>>();
        let merged = received.into_values().filter_map(|next| match known.get(&next.id) {
            None => Some(next),
            Some(&known) => Some(known.clone().merged(next)).filter(|merged| merged != known),
        });
        self.save(&mut transaction, merged, now).await?;
        mark_published(&mut *transaction, &told, now).await?;
        sqlx::query("INSERT OR REPLACE INTO monitoring_exchange (store, position) VALUES (?, ?)").bind(&store).bind(page.after).execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }
}

async fn unpublished(connection: &mut SqliteConnection, probes: &[ProbeIdentity<'_>], before: Timestamp, now: Timestamp) -> Result<Vec<Record>, StoreError> {
    const HOUR: Duration = Duration::from_hours(1);
    sqlx::query("DELETE FROM monitoring_publication WHERE at <= ?").bind(UnixNanos::from(before)).execute(&mut *connection).await?;
    let published = sqlx::query_as::<_, (Text<Uuid>, UnixNanos)>("SELECT subject, at FROM monitoring_publication").fetch_all(&mut *connection).await?;
    let published = published.into_iter().map(|(Text(subject), at)| (subject, Timestamp::from(at))).collect::<BTreeMap<_, _>>();
    let occurrences = sqlx::query_scalar(
        "
        SELECT record FROM monitoring_occurrence WHERE (occurrence, transition) NOT IN (SELECT subject, transition FROM monitoring_publication) AND occurrence IN (
            SELECT occurrence FROM monitoring_occurrence INDEXED BY monitoring_occurrence_open WHERE open
            UNION ALL SELECT occurrence FROM monitoring_occurrence INDEXED BY monitoring_occurrence_history WHERE through > ?
            UNION ALL SELECT occurrence FROM monitoring_queue
        )
        ",
    );
    let occurrences = contents(occurrences.bind(UnixNanos::from(before)).fetch_all(&mut *connection).await?);
    let silences = silences(&mut *connection).await?.into_iter().filter(|silence| silence.until > now);
    let series = sqlx::query_as::<_, (String, Json<Vec<Series>>)>(
        "SELECT definition, json_group_array(json_object('rule', rule, 'subject', json(subject), 'latest', json(latest))) FROM monitoring_series GROUP BY definition",
    );
    let series = series.fetch_all(&mut *connection).await?.into_iter().map(|(definition, Json(series))| Record::Series { definition, through: now, series });
    let mut days = Vec::new();
    for probe in probes {
        for day in checked_days(&mut *connection, *probe).await? {
            let known = published.get(&identifier(&(BTreeMap::from(*probe), day.start)));
            if known.is_none_or(|at| *at < day.end && now.duration_since(*at).unsigned_abs() >= HOUR) {
                let checks = Some(checks(&mut *connection, *probe, day.clone()).await?).filter(|checks| !checks.is_empty());
                days.extend(checks.map(|checks| Record::Checks { probe: BTreeMap::from(*probe), day: day.start, checks }));
            }
        }
    }
    let states = silences.map(Record::Silence).chain(series).filter(|record| !published.contains_key(&record.subject()));
    Ok(chain!(occurrences.into_iter().map(Record::Occurrence), states, days).collect())
}

async fn mark_published(connection: impl SqliteExecutor<'_>, told: &[(Uuid, Uuid)], at: Timestamp) -> Result<(), StoreError> {
    let mark = sqlx::query(
        "
        INSERT OR REPLACE INTO monitoring_publication (subject, transition, at) SELECT value ->> 0, value ->> 1, ?2 FROM json_each(?1)
        WHERE NOT EXISTS (SELECT 1 FROM monitoring_occurrence WHERE occurrence = value ->> 0 AND transition <> value ->> 1) ORDER BY key
        ",
    );
    mark.bind(Json(told)).bind(UnixNanos::from(at)).execute(connection).await?;
    Ok(())
}
