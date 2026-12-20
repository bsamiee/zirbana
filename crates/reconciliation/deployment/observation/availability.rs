use core::time::Duration;
use std::path::Path;

use jiff::{SignedDuration, Timestamp};
use reqwest::{Client, Url};
use serde::Serialize;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use zirbana_metrics::availability::{Alert, AlertState, Availability, Objective, Probe, ProbeKey, Sample, slot};
use zirbana_metrics::history::{History, Retained};

use super::Error;

#[derive(Debug, Clone, Copy)]
pub struct Schedule(SignedDuration);

#[derive(Debug, Serialize)]
pub struct Measurement<'a> {
    pub probe: ProbeKey<'a>,
    #[serde(flatten)]
    pub sample: Sample,
    pub retention: Retained,
}

#[derive(Debug, Serialize)]
pub struct Report<'a> {
    pub probe: ProbeKey<'a>,
    pub evaluated_at: Timestamp,
    pub through: Timestamp,
    pub target: f64,
    pub measured: Availability,
    pub availability: Option<f64>,
    pub met: Option<bool>,
    pub alert: Option<AlertState>,
}

pub fn client() -> Result<Client, Error> { Ok(Client::builder().redirect(reqwest::redirect::Policy::none()).build()?) }

impl Schedule {
    pub fn new(every: Duration) -> Result<Self, Error> { SignedDuration::try_from(every).ok().filter(|duration| duration.is_positive()).map(Self).ok_or(Error::Cadence) }

    pub fn current(self, now: Timestamp) -> Result<Timestamp, Error> { slot(now, self.0.unsigned_abs()).ok_or(Error::Cadence) }

    pub async fn watch<E: From<Error>>(self, shutdown: impl Future<Output = ()>, mut sample: impl AsyncFnMut(Timestamp) -> Result<(), E>) -> Result<(), E> {
        let mut shutdown = core::pin::pin!(shutdown);
        let mut scheduled = self.current(Timestamp::now())?;
        loop {
            let now = Timestamp::now();
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                () = tokio::time::sleep(scheduled.duration_since(now).max(SignedDuration::ZERO).unsigned_abs()) => (),
            }
            sample(scheduled).await?;
            let now = Timestamp::now();
            scheduled = self.current(now)?.max(scheduled).checked_add(self.0).map_err(|_| Error::Cadence)?;
        }
    }
}

pub async fn sample<'a>(history: &History, client: &Client, probe: &'a Probe, namespace: &'a str, environment: &'a str, scheduled: Timestamp) -> Result<Measurement<'a>, Error> {
    let sample = probe.run(client, scheduled).await;
    let batch = probe.batch(&sample, namespace, environment).ok_or(Error::ProbeTime)?;
    let retention = history.record(&batch, sample.observed, None).await?;
    let probe = ProbeKey { namespace, environment, name: &probe.name, vantage: &probe.vantage };
    Ok(Measurement { probe, sample, retention })
}

pub async fn objective<'a>(history: &History, probe: ProbeKey<'a>, objective: Objective, alert: Option<Alert>, through: Timestamp, evaluated_at: Timestamp) -> Result<Report<'a>, Error> {
    (through <= evaluated_at).then_some(()).ok_or(zirbana_metrics::error::HistoryError::Times { since: evaluated_at, until: through })?;
    let window = alert.map_or(objective.window(), |rule| objective.window().max(rule.long_window()));
    let complete = slot(through, objective.cadence()).ok_or(Error::Cadence)?;
    let since = complete.checked_sub(SignedDuration::try_from(window).unwrap_or(SignedDuration::MAX)).unwrap_or(Timestamp::MIN);
    let readings = history.probes(evaluated_at, since..=through, probe).await?;
    let (measured, alert) = objective.report(readings, through, alert);
    let availability = measured.error_rate().map(|rate| 1.0 - rate);
    let target = objective.target();
    Ok(Report { probe, evaluated_at, through, target, measured, availability, met: availability.map(|value| value >= target), alert })
}

pub async fn notify(path: &Path, client: &Client, endpoint: Url, timeout: Duration, objective: Objective, rule: Alert, report: &Report<'_>) -> Result<(), Error> {
    let identity = serde_json::to_string(&(&report.probe, endpoint.as_str(), objective, rule))?;
    let options = SqliteConnectOptions::new().filename(path);
    let pool = SqlitePoolOptions::new().max_connections(1).connect_with(options).await?;
    sqlx::raw_sql(include_str!("notifications.sql")).execute(&pool).await?;
    let firing = match report.alert {
        Some(AlertState::Firing { .. }) => Some(true),
        Some(AlertState::Clear { .. }) => Some(false),
        Some(AlertState::Unknown { .. }) | None => None,
    };
    if let Some(firing) = firing {
        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
        let previous = sqlx::query_scalar::<_, bool>("SELECT firing FROM objective_state WHERE identity = ?").bind(&identity).fetch_optional(&mut *transaction).await?;
        let through = (report.through.as_nanosecond() ^ i128::MIN).to_be_bytes();
        let advanced = sqlx::query(
            "INSERT INTO objective_state (identity, through, firing) VALUES (?, ?, ?)
             ON CONFLICT(identity) DO UPDATE SET through = excluded.through, firing = excluded.firing
             WHERE excluded.through > objective_state.through",
        )
        .bind(&identity)
        .bind(through.as_slice())
        .bind(firing)
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            != 0;
        if advanced && previous.unwrap_or_default() != firing {
            sqlx::query("INSERT INTO objective_notifications (identity, payload) VALUES (?, ?)").bind(&identity).bind(serde_json::to_string(report)?).execute(&mut *transaction).await?;
        }
        transaction.commit().await?;
    }
    while let Some((sequence, delivery, payload)) =
        sqlx::query_as::<_, (i64, String, String)>("SELECT sequence, delivery, payload FROM objective_notifications WHERE identity = ? ORDER BY sequence LIMIT 1")
            .bind(&identity)
            .fetch_optional(&pool)
            .await?
    {
        let status = client
            .post(endpoint.clone())
            .timeout(timeout)
            .header("Idempotency-Key", delivery)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .status();
        status.is_success().then_some(()).ok_or(Error::Webhook(status))?;
        sqlx::query("DELETE FROM objective_notifications WHERE sequence = ?").bind(sequence).execute(&pool).await?;
    }
    Ok(())
}
