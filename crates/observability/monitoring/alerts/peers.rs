use core::{fmt, time::Duration};
use std::collections::BTreeMap;

use jiff::Timestamp;
use opentelemetry::KeyValue;
use opentelemetry_proto::tonic::logs::v1::{LogRecord, SeverityNumber};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::types::{Json, Text};
use sqlx_sqlite::{SqliteConnection, SqliteExecutor};
use uuid::Uuid;
use zirbana_telemetry::signals::{log_record, text};
use zirbana_telemetry::storage::{BatchFilter, Query, StoreError, UnixNanos};
use zirbana_telemetry::{Batch, ServiceIdentity, Signal, TelemetryStore};

use super::occurrences::{Occurrence, Silence, apply, enforce, identifier, lies_within, merge};
use super::receivers::Receiver;
use super::{Evaluation, Severity, labels};
use crate::objectives::checks::{checked_days, results, save_checks};
use crate::probes::{CheckResult, ProbeIdentity};
use crate::storage::{MonitoringStore, contents};
use crate::thresholds::metrics::{Series, known_series, remember};

// --- [VALUES] --------------------------------------------------------------------------

const EVENT: &str = "alert.state";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Peers<'monitor> {
    pub telemetry: &'monitor TelemetryStore,
    pub origin: ServiceIdentity,
    pub definitions: &'monitor [&'monitor str],
    pub probes: &'monitor [ProbeIdentity<'monitor>],
    pub receivers: &'monitor [Receiver],
    pub wait: Duration,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Record {
    Occurrence(Occurrence),
    Silence(Silence),
    Series { definition: String, series: Vec<Series> },
    Evaluation(Evaluation<Value>),
    Checks { probe: BTreeMap<String, String>, day: Timestamp, checks: Vec<CheckResult> },
}

impl Record {
    const RECORD: &str = "alert.record";

    fn transition(&self) -> (Uuid, Uuid) {
        let subject = match self {
            Self::Occurrence(occurrence) => return (occurrence.transition(), occurrence.id),
            Self::Evaluation(Evaluation { definition, through, .. }) => return (identifier(&(definition, through)), identifier(definition)),
            Self::Silence(silence) => identifier(silence),
            Self::Series { definition, series } => identifier(&(definition, series.iter().map(|series| (&series.rule, &series.subject)).collect::<Vec<_>>())),
            Self::Checks { probe, day, .. } => identifier(&(probe, day)),
        };
        (subject, subject)
    }

    fn encode(&self, at: Timestamp) -> serde_json::Result<LogRecord> {
        let (severity, attributes) = match self {
            Self::Occurrence(occurrence @ Occurrence { id, alert, severity, acknowledged, .. }) => {
                let attributes = [("occurrence", id.to_string()), ("definition", alert.definition.clone()), ("rule", alert.rule.clone()), ("severity", severity.to_string())];
                let attributes = attributes.map(|(name, value)| KeyValue::new(format!("alert.{name}"), value));
                (if occurrence.is_open() && acknowledged.is_none() { SeverityNumber::from(*severity) } else { SeverityNumber::Info }, Vec::from(attributes))
            }
            Self::Silence(Silence { definition, .. }) | Self::Series { definition, .. } | Self::Evaluation(Evaluation { definition, .. }) =>
                (SeverityNumber::Info, vec![KeyValue::new("alert.definition", definition.clone())]),
            Self::Checks { .. } => (SeverityNumber::Info, Vec::new()),
        };
        let record = KeyValue::new(Self::RECORD, serde_json::to_string(self)?);
        Ok(log_record(at, severity, EVENT, self.to_string(), attributes.into_iter().chain([record])))
    }

    fn decode(record: &LogRecord) -> Option<serde_json::Result<Self>> {
        let encoded = text(&record.attributes, Self::RECORD).filter(|_| record.event_name == EVENT)?;
        Some(Self::deserialize(&mut serde_json::Deserializer::from_str(encoded)))
    }
}

impl fmt::Display for Record {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Occurrence(occurrence) => write!(out, "{occurrence}"),
            Self::Silence(silence) => write!(out, "{silence}"),
            Self::Series { definition, series } => write!(out, "{} series known to the absence rules of {definition}", series.len()),
            Self::Evaluation(Evaluation { definition, through, alerts, .. }) => write!(out, "{} alerts of {definition} evaluated at {through}", alerts.len()),
            Self::Checks { probe, day, checks } => write!(out, "{} checks of the day from {day}{}", checks.len(), labels(probe)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl MonitoringStore {
    pub async fn exchange(&self, peers: &Peers<'_>, now: Timestamp) -> Result<(), StoreError> {
        self.receive(peers, now).await?;
        self.publish(peers, now).await
    }

    pub async fn forward<Evidence: Serialize>(&self, evaluation: &Evaluation<Evidence>) -> Result<(), StoreError> {
        let forward = sqlx::query(
            "
            insert into monitoring_evaluation (definition, through, continued, forwarded) values (?1, ?2, false, ?3)
            on conflict (definition) do update set through = excluded.through, continued = false, forwarded = excluded.forwarded where excluded.through > through
            ",
        );
        let record = Json(Record::Evaluation(evaluation.encode()?));
        forward.bind(&evaluation.definition).bind(UnixNanos::from(evaluation.through)).bind(record).execute(self.database.writer().await?).await?;
        Ok(())
    }

    async fn publish(&self, Peers { telemetry, origin, probes, .. }: &Peers<'_>, now: Timestamp) -> Result<(), StoreError> {
        const DAY: Duration = Duration::from_hours(24);
        let kept = telemetry.retention().await?.get(&Signal::Logs).map_or(DAY, |limits| DAY.min(limits.age / 2));
        let mut transaction = self.database.begin().await?;
        let records = unpublished(&mut transaction, probes, now.saturating_sub(kept).unwrap_or(Timestamp::MIN), now).await?;
        transaction.commit().await?;
        let mut told = BTreeMap::new();
        for record in records {
            let (log, (transition, subject)) = (record.encode(now).map_err(|source| sqlx::Error::Encode(source.into()))?, record.transition());
            let identity = if let Record::Evaluation(_) = record { subject } else { transition };
            match telemetry.record(&Batch::new(origin.attributes(), [log]), now, Some(identity)).await {
                Err(error @ StoreError::Oversized { .. }) => tracing::warn!(%error, %record, "alert state is too large for the history"),
                stored => stored.map(drop)?,
            }
            told.insert(transition, subject);
        }
        mark_published(self.database.writer().await?, &told, now).await
    }

    async fn receive(&self, Peers { telemetry, origin, definitions, probes, receivers, wait }: &Peers<'_>, now: Timestamp) -> Result<(), StoreError> {
        let store = telemetry.identity().await?.to_string();
        let position = self.database.position(&store).await?.unwrap_or(0);
        let states = BatchFilter { signal: Some(Signal::Logs), event: Some(EVENT.to_owned()), ..BatchFilter::default() };
        let ServiceIdentity { namespace, environment, name, .. } = origin.clone();
        let query = Query { origin: ServiceIdentity { namespace, environment, name, ..ServiceIdentity::default() }, after: Some(position), ..Query::from(states) };
        let page = telemetry.read(&query, now).await?;
        let records = page.log_records().filter_map(|(_, log)| Record::decode(log));
        let records = records.filter_map(|read| read.inspect_err(|error| tracing::warn!(%error, "alert state of the history is unreadable")).ok()).collect::<Vec<_>>();
        let is_concerned = |definition: &str| definitions.iter().any(|parent| lies_within(definition, parent));
        let hold = receivers.first().map_or(*wait, |_| Duration::ZERO);
        let mut transaction = self.database.begin().await?;
        let told = records.iter().filter(|record| !matches!(record, Record::Checks { .. })).map(Record::transition).collect::<BTreeMap<_, _>>();
        let mut received = Vec::new();
        for record in records {
            match record {
                Record::Occurrence(occurrence) if is_concerned(&occurrence.alert.definition) => received.push(occurrence),
                Record::Silence(silence) => enforce(&mut transaction, &silence).await?,
                Record::Series { definition, series } if is_concerned(&definition) => {
                    let known = known_series(&mut *transaction, &definition).await?;
                    remember(&mut *transaction, &definition, known.into_iter().chain(series)).await?;
                }
                Record::Evaluation(evaluation) if is_concerned(&evaluation.definition) => apply(&mut transaction, &evaluation, receivers, hold).await?,
                Record::Occurrence(_) | Record::Series { .. } | Record::Evaluation(_) => {}
                Record::Checks { probe, checks, .. } => {
                    let location = probe.get("location").map_or_default(String::as_str);
                    for own in probes.iter().filter(|own| BTreeMap::from(ProbeIdentity { location, ..**own }) == probe) {
                        save_checks(&mut *transaction, *own, location, &checks).await?;
                    }
                }
            }
        }
        merge(&mut transaction, received, *wait).await?;
        mark_published(&mut *transaction, &told, now).await?;
        sqlx::query("insert or replace into checkpoint (source, position) values (?, ?)").bind(&store).bind(page.after).execute(&mut *transaction).await?;
        Ok(transaction.commit().await?)
    }
}

impl From<Severity> for SeverityNumber {
    fn from(severity: Severity) -> Self {
        match severity {
            Severity::Info => Self::Info,
            Severity::Warning => Self::Warn,
            Severity::Error => Self::Error,
            Severity::Critical => Self::Fatal,
        }
    }
}

async fn unpublished(connection: &mut SqliteConnection, probes: &[ProbeIdentity<'_>], before: Timestamp, now: Timestamp) -> Result<Vec<Record>, StoreError> {
    const HOUR: Duration = Duration::from_hours(1);
    sqlx::query("delete from monitoring_publication where at <= ?").bind(UnixNanos::from(before)).execute(&mut *connection).await?;
    let published = sqlx::query_as::<_, (Text<Uuid>, Text<Uuid>, UnixNanos)>("select subject, transition, at from monitoring_publication").fetch_all(&mut *connection).await?;
    let published = published.into_iter().map(|(Text(subject), Text(transition), at)| (subject, (transition, Timestamp::from(at)))).collect::<BTreeMap<_, _>>();
    let states = sqlx::query_scalar(
        "
        select json_object('occurrence', json(record)) from monitoring_occurrence
        where (occurrence, transition) not in (select subject, transition from monitoring_publication) and occurrence in (
            select occurrence from monitoring_occurrence indexed by monitoring_occurrence_open where open
            union all select occurrence from monitoring_occurrence indexed by monitoring_occurrence_history where through > ?1
            union all select occurrence from monitoring_occurrence where queue <> '{}'
        )
        union all select json_object('silence', json(record)) from monitoring_silence where until > ?2
        union all select json_object('series', json_object('definition', definition, 'series', json(series))) from monitoring_evaluation where series <> '[]'
        union all select forwarded from monitoring_evaluation where forwarded is not null and through > ?1
        ",
    );
    let states = contents::<Record>(states.bind(UnixNanos::from(before)).bind(UnixNanos::from(now)).fetch_all(&mut *connection).await?);
    let mut days = Vec::new();
    for probe in probes {
        for day in checked_days(&mut *connection, *probe).await? {
            let known = published.get(&identifier(&(BTreeMap::from(*probe), day.start)));
            if known.is_none_or(|(_, at)| *at < day.end && now.duration_since(*at).unsigned_abs() >= HOUR) {
                let checks = results(&mut *connection, *probe, day.clone()).await?.into_iter().filter(|check| !check.is_imported).collect();
                days.push(Record::Checks { probe: BTreeMap::from(*probe), day: day.start, checks });
            }
        }
    }
    let is_new = |record: &Record| {
        let (transition, subject) = record.transition();
        published.get(&subject).is_none_or(|(former, _)| *former != transition)
    };
    let states = states.into_iter().filter(is_new);
    Ok(states.chain(days).collect())
}

async fn mark_published(connection: impl SqliteExecutor<'_>, told: &BTreeMap<Uuid, Uuid>, at: Timestamp) -> Result<(), StoreError> {
    let mark = sqlx::query(
        "
        insert or replace into monitoring_publication (subject, transition, at) select value, key, ?2 from json_each(?1)
        where not exists (select 1 from monitoring_occurrence where occurrence = value and transition <> key)
        ",
    );
    mark.bind(Json(told)).bind(UnixNanos::from(at)).execute(connection).await?;
    Ok(())
}
