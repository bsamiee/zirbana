use core::fmt;
use core::ops::RangeInclusive;
use core::time::Duration;

use futures::Stream;
use jiff::Timestamp;
use jiff::fmt::friendly::SpanPrinter;
use reqwest::header::HeaderMap;
use reqwest::{Client, ClientBuilder, Method, StatusCode, Url};
use serde::Serialize;
use zirbana_telemetry::availability::{Alert, Objective, Probe, Sample};
use zirbana_telemetry::history::{History, Retained};
use zirbana_telemetry::otlp::Batch;

use super::Failure;

#[derive(Debug, Serialize)]
pub struct Measurement<'probe> {
    #[serde(flatten)]
    pub sample: Sample<'probe>,
    pub retention: Retained,
}

#[derive(Debug, Serialize)]
pub struct Report<'probe> {
    pub probe: Probe<'probe>,
    pub evaluated_at: Timestamp,
    pub through: Timestamp,
    #[serde(flatten)]
    pub evidence: zirbana_telemetry::availability::Report,
}

impl fmt::Display for Measurement<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sample = &self.sample;
        write!(out, "{} · {} {} · {} · {:.3}s · {sample}", sample.observed, sample.method, sample.endpoint, sample.probe.vantage, sample.elapsed.as_secs_f64())?;
        sample.failure.iter().try_for_each(|failure| write!(out, " · {failure}"))
    }
}

impl fmt::Display for Report<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let duration = |value| SpanPrinter::new().unsigned_duration_to_string(&value);
        let evidence = &self.evidence;
        let met = match evidence.met {
            Some(true) => "met",
            Some(false) => "missed",
            None => "undetermined",
        };
        let measured = evidence.measured;
        writeln!(
            out,
            "{}/{} · {} at {} through {} · objective {:.3}% {met} over {}",
            self.probe.namespace,
            self.probe.environment,
            self.probe.name,
            self.probe.vantage,
            self.through,
            100.0 * evidence.target,
            duration(evidence.window)
        )?;
        writeln!(out, "{} available, {} failed, {} unobserved", measured.available, measured.failed, measured.expected.saturating_sub(measured.available.saturating_add(measured.failed)))?;
        evidence.availability.iter().try_for_each(|availability| writeln!(out, "Availability {:.3}%", 100.0 * availability))?;
        evidence.outages.iter().try_for_each(|outage| {
            write!(out, "Outage from {}", outage.began)?;
            outage.recovered.iter().try_for_each(|recovered| write!(out, " through {recovered}"))?;
            outage.causes.iter().try_for_each(|cause| write!(out, " · {cause}"))?;
            writeln!(out)
        })?;
        evidence.alerts.iter().try_for_each(|alert| {
            let status = match alert.firing {
                Some(true) => "firing",
                Some(false) => "clear",
                None => "undetermined",
            };
            writeln!(out, "Alert {} and {} · {status} · burn {:.2}×", duration(alert.rule.short), duration(alert.rule.long), alert.burn)
        })
    }
}

fn direct(client: ClientBuilder) -> ClientBuilder { client.redirect(reqwest::redirect::Policy::none()) }

pub fn samples(
    probe: Probe<'_>,
    endpoint: Url,
    method: Method,
    headers: HeaderMap,
    every: Duration,
    timeout: Duration,
    expected: RangeInclusive<StatusCode>,
) -> Result<impl Stream<Item = Sample<'_>>, Failure> {
    Ok(probe.samples(every, expected, direct, move |client| client.request(method.clone(), endpoint.clone()).timeout(timeout).headers(headers.clone()))?)
}

pub async fn sample<'probe>(history: &History, sample: Sample<'probe>) -> Result<Measurement<'probe>, Failure> {
    let batch = Batch::from(&sample);
    let retention = history.record(&batch, sample.observed, None).await?;
    Ok(Measurement { sample, retention })
}

pub async fn objective<'probe>(history: &History, probe: Probe<'probe>, objective: &Objective, through: Timestamp, evaluated_at: Timestamp) -> Result<Report<'probe>, Failure> {
    (through <= evaluated_at).then_some(()).ok_or(zirbana_telemetry::errors::HistoryFailure::Times { since: through, until: evaluated_at })?;
    let readings = history.probes(evaluated_at, objective.evidence(through), probe).await?;
    Ok(Report { probe, evaluated_at, through, evidence: objective.report(readings, through) })
}

pub async fn notify(history: &History, endpoint: Url, timeout: Duration, rule: Alert, report: &Report<'_>) -> Result<(), Failure> {
    #[derive(Serialize)]
    struct Declared {
        target: f64,
        window: Duration,
        cadence: u128,
    }
    matches!(endpoint.scheme(), "http" | "https").then_some(()).ok_or(zirbana_telemetry::availability::DeclarationError::Endpoint)?;
    let evidence = &report.evidence;
    let declared = Declared { target: evidence.target, window: evidence.window, cadence: evidence.every.as_nanos() };
    let identity = serde_json::to_string(&(&report.probe, endpoint.as_str(), declared, rule))?;
    let firing = evidence.alerts.iter().find(|alert| alert.rule == rule).and_then(|alert| alert.firing);
    if let Some(firing) = firing {
        history.advance_alert(&identity, report.through, firing, &serde_json::to_string(report)?).await?;
    }
    let Some(first) = history.pending_alert(&identity).await? else { return Ok(()) };
    let client = direct(Client::builder()).build()?;
    let mut pending = Some(first);
    while let Some(notification) = pending {
        let status = client
            .post(endpoint.clone())
            .timeout(timeout)
            .header("Idempotency-Key", notification.delivery)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(notification.payload)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .status();
        status.is_success().then_some(()).ok_or(Failure::Webhook(status))?;
        history.acknowledge_alert(notification.sequence).await?;
        pending = history.pending_alert(&identity).await?;
    }
    Ok(())
}
