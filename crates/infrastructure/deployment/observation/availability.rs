use core::fmt;
use core::time::Duration;

use jiff::Timestamp;
use jiff::fmt::friendly::SpanPrinter;
use reqwest::{Client, Url};
use serde::Serialize;
use zirbana_monitoring::objectives::AlertRule;
use zirbana_monitoring::objectives::ObjectiveReport;
use zirbana_monitoring::probes::{Check, CheckResult, ProbeIdentity};
use zirbana_monitoring::{InvalidSetting, MonitoringStore, ServiceLevelObjective};
use zirbana_telemetry::TelemetryStore;
use zirbana_telemetry::storage::WriteResult;

use super::Failure;

#[derive(Debug, Serialize)]
pub struct Measurement<'probe> {
    #[serde(flatten)]
    pub check: Check<'probe>,
    pub stored: WriteResult,
}

#[derive(Debug, Serialize)]
pub struct Report<'probe> {
    pub probe: ProbeIdentity<'probe>,
    pub evaluated_at: Timestamp,
    pub through: Timestamp,
    #[serde(flatten)]
    pub evidence: ObjectiveReport,
}

impl fmt::Display for Measurement<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let check = &self.check;
        write!(out, "{} · {} {} · {} · {:.3}s · {check}", check.observed, check.method, check.endpoint, check.probe.location, check.elapsed.as_secs_f64())?;
        check.failure.iter().try_for_each(|failure| write!(out, " · {failure}"))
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
            self.probe.location,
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
            writeln!(out, "Alert {} and {} · {status} · burn {:.2}×", duration(alert.rule.short), duration(alert.rule.long), alert.burn_rate)
        })
    }
}

pub async fn record<'probe>(store: &TelemetryStore, checks: &MonitoringStore, check: Check<'probe>, retention: Duration) -> Result<Measurement<'probe>, Failure> {
    checks.record_result(check.probe, &CheckResult::from(&check)).await?;
    checks.delete_results_before(check.observed.checked_sub(retention).unwrap_or(Timestamp::MIN)).await?;
    let stored = store.record(&check.to_batch(), check.observed, None).await?;
    Ok(Measurement { check, stored })
}

pub async fn objective<'probe>(
    checks: &MonitoringStore,
    probe: ProbeIdentity<'probe>,
    objective: &ServiceLevelObjective,
    through: Timestamp,
    evaluated_at: Timestamp,
) -> Result<Report<'probe>, Failure> {
    (through <= evaluated_at).then_some(()).ok_or(Failure::Period { through, evaluated_at })?;
    let results = checks.check_results(probe, objective.range(through)).await?;
    Ok(Report { probe, evaluated_at, through, evidence: objective.evaluate(results, through) })
}

pub async fn notify(store: &MonitoringStore, endpoint: Url, timeout: Duration, rule: AlertRule, report: &Report<'_>) -> Result<(), Failure> {
    #[derive(Serialize)]
    struct Declared {
        target: f64,
        window: Duration,
        interval: u128,
    }
    matches!(endpoint.scheme(), "http" | "https").ok_or_else(|| InvalidSetting { setting: "webhook", reason: "is no HTTP or HTTPS address".to_owned() })?;
    let evidence = &report.evidence;
    let declared = Declared { target: evidence.target, window: evidence.window, interval: evidence.interval.as_nanos() };
    let identity = serde_json::to_string(&(&report.probe, endpoint.as_str(), declared, rule))?;
    let firing = evidence.alerts.iter().find(|alert| alert.rule == rule).and_then(|alert| alert.firing);
    if let Some(firing) = firing {
        store.record_alert(&identity, report.through, firing, &serde_json::to_string(report)?).await?;
    }
    let Some(first) = store.pending_notification(&identity).await? else { return Ok(()) };
    let client = Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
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
        store.acknowledge_notification(notification.sequence).await?;
        pending = store.pending_notification(&identity).await?;
    }
    Ok(())
}
