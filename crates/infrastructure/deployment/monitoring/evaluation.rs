use core::{num::NonZero, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::{HOST_NAME, SYSTEM_FILESYSTEM_MODE};
use opentelemetry_semantic_conventions::metric::SYSTEM_FILESYSTEM_UTILIZATION;
use reqwest::StatusCode;
use serde_json::json;
use tokio::time::{MissedTickBehavior, interval};
use zirbana::monitoring::{DefaultAlert, Heartbeat, Objective};
use zirbana::telemetry::Alert;
use zirbana_monitoring::alerts::{Bound, Severity, ThresholdRule};
use zirbana_monitoring::objectives::BurnRateRule;
use zirbana_monitoring::probes::{HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::Destination;
use zirbana_monitoring::storage::lifecycle::{Evaluation, Observation};
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};
use zirbana_telemetry::storage::{Query, Sample, StoredSeries, TelemetryStore};

use super::{
    Measurements, NOTIFY_TIMEOUT, Route, Settings,
    heartbeat::{self, Health},
};
use crate::{DeploymentError, FailureClass, host::Run};

// --- [TYPES] ---------------------------------------------------------------------------

struct Metric<'setting> {
    rule: ThresholdRule,
    name: &'setting str,
    service: Option<&'setting str>,
    reading: Reading,
    severity: Severity,
    managed: bool,
}

#[derive(Clone, Copy)]
enum Reading {
    Value,
    Rate,
    Increase(Duration),
}

impl Settings {
    fn scope(&self) -> String { format!("{}/{}", self.namespace, self.environment) }

    fn definition(&self, category: &str) -> String { format!("{}/{}/{category}", self.scope(), self.machine) }

    fn rule(&self, default: DefaultAlert) -> Option<String> { super::rule(Some(&self.disabled), &self.rules, default) }

    fn metrics(&self) -> Result<Vec<Metric<'_>>, DeploymentError> {
        let stale = self.period.saturating_mul(3);
        let above = |limit| Bound::Above { limit, fresh_for: stale };
        let below = |limit| Bound::Below { limit, fresh_for: stale };
        let instant = Duration::ZERO;
        let restart_window = self.period.saturating_mul(5);
        let default = [
            (DefaultAlert::DiskFull, SYSTEM_FILESYSTEM_UTILIZATION, above(0.9), self.period, Reading::Value, Severity::Warning),
            (DefaultAlert::RelayStuck, "queue.outbox.oldest_pending", above(self.period.saturating_mul(5).as_secs_f64()), instant, Reading::Value, Severity::Error),
            (DefaultAlert::RestartLoop, "container.restarts", above(2.0), instant, Reading::Increase(restart_window), Severity::Error),
            (DefaultAlert::RestartLoop, "daemon.restarts", above(2.0), instant, Reading::Increase(restart_window), Severity::Error),
            (DefaultAlert::DatabaseUnreachable, "postgres.up", below(0.5), instant, Reading::Value, Severity::Critical),
            (DefaultAlert::CertificateExpiring, "route.certificate.validity", below(Duration::from_hours(14 * 24).as_secs_f64()), instant, Reading::Value, Severity::Warning),
        ];
        let default = default.into_iter().filter_map(|(kind, metric, bound, held, reading, severity)| {
            Some(Metric { rule: ThresholdRule { name: self.rule(kind)?, bound, held }, name: metric, service: None, reading, severity, managed: true })
        });
        let custom = self.rules.iter().map(|Alert { rule, metric, service, rate, severity }| {
            Ok(Metric {
                rule: rule.as_ref().parse()?,
                name: metric,
                service: service.as_ref().map(AsRef::as_ref),
                reading: if *rate { Reading::Rate } else { Reading::Value },
                severity: *severity,
                managed: false,
            })
        });
        default.map(Ok).chain(custom).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn objective(held: &Objective) -> Result<ServiceLevelObjective, DeploymentError> {
    let alerts = held.alerts.iter().map(|rate| BurnRateRule { name: rate.name.to_string(), budget: rate.budget, short: rate.short.into(), long: rate.long.into() });
    Ok(ServiceLevelObjective::new(held.name.to_string(), held.target, held.window.into(), held.every.into(), alerts)?)
}

pub(super) async fn evaluate(run: &Run, settings: &Settings, store: &MonitoringStore) -> Result<(), DeploymentError> {
    let started = Timestamp::now();
    let age = settings.objectives.iter().map(|held| Duration::from(held.window)).max().unwrap_or_default().max(super::DEFAULT_RETENTION);
    store.retain(age).await?;
    let telemetry = settings.collection.as_ref().map(|held| (held, TelemetryStore::new(&held.database)));
    let metrics = settings.metrics()?;
    let destinations = &settings.destinations();
    let assigned = settings.objectives.iter().map(|held| held.name.to_string()).collect();
    store.retain_definitions(&settings.definition("objectives"), &assigned, Timestamp::now()).await?;
    let health = settings.health.as_ref().map(Health::store);
    let evaluate = async || {
        let (metric, routes) = tokio::join!(measure(settings, store, telemetry.as_ref(), &metrics, destinations), routes(run, settings, store, destinations));
        let retained = store.retain_alerts(settings.retain, Timestamp::now()).await.map_err(DeploymentError::from);
        let result = crate::errors::both(crate::errors::both(metric, routes), retained).map(|((covered, ()), ())| covered);
        let marked = settings.health.as_ref().zip(health.as_ref()).map(|(health, counters)| {
            let healthy = destinations.len() == settings.receivers.len() && result.as_ref().is_ok_and(|healthy| *healthy);
            health.record(counters, settings, heartbeat::worker(&settings.machine, None), Timestamp::now(), healthy)
        });
        crate::errors::both(result, OptionFuture::from(marked).await.transpose()).map(drop)
    };
    let lifetime = &run.unlimited();
    let scope = &settings.scope();
    let deliveries = destinations.iter().map(|destination| {
        cycle(lifetime, settings.period, async move || {
            let report = store.deliver_to(scope, slice::from_ref(destination), Timestamp::now()).await?;
            report.failures.iter().for_each(|failure| tracing::warn!(error = %failure, "alert delivery failed"));
            Ok(())
        })
    });
    let report = settings.health.as_ref().and_then(|status| status.report.as_ref());
    let heartbeat = report
        .zip(health.as_ref())
        .map(|(report, counters)| {
            let client = reqwest::Client::builder().timeout(NOTIFY_TIMEOUT).redirect(reqwest::redirect::Policy::none()).build().map_err(network)?;
            Ok::<_, DeploymentError>(async move {
                cycle(lifetime, report.policy.every.into(), async || {
                    let sending = Health::ready(counters, report, settings, &client, started).await?.then(|| ping(&client, &report.policy));
                    OptionFuture::from(sending).await.transpose().map(drop)
                })
                .await
            })
        })
        .transpose()?;
    let objectives = settings
        .objectives
        .iter()
        .map(|held| {
            let identity = ProbeIdentity { namespace: settings.namespace.as_ref(), environment: settings.environment.as_ref(), name: held.name.as_ref(), location: settings.machine.as_ref() };
            let probe = Probe::new(identity, Target::try_from(held.endpoint.clone())?, &[], held.every.into())?.timeout(held.timeout.unwrap_or(held.every).into());
            Ok::<_, DeploymentError>(probe_objective(settings, store, health.as_ref(), held, destinations, (identity, probe, objective(held)?)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    tokio::join!(cycle(lifetime, settings.period, evaluate), join_all(deliveries), join_all(objectives), OptionFuture::from(heartbeat));
    Ok(())
}

async fn cycle(run: &Run, period: Duration, mut work: impl AsyncFnMut() -> Result<(), DeploymentError>) {
    let mut clock = interval(period);
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut ticks = pin!(stream::poll_fn(|context| clock.poll_tick(context).map(Some)).take_until(run.interrupted()));
    while ticks.next().await.is_some() {
        if let Err(error) = work().await {
            tracing::warn!(error = %error, "monitoring evaluation failed");
        }
    }
}

async fn measure(
    settings: &Settings,
    store: &MonitoringStore,
    telemetry: Option<&(&Measurements, TelemetryStore)>,
    metrics: &[Metric<'_>],
    destinations: &[Destination<'_>],
) -> Result<bool, DeploymentError> {
    let definition = settings.definition("metrics");
    let through = Timestamp::now();
    let Some((sources, telemetry)) = telemetry else {
        store.observe(&definition, Evaluation::default(), through, destinations).await?;
        return Ok(true);
    };
    let rules = metrics.iter().map(|metric| metric.rule.name.clone()).collect::<BTreeSet<_>>();
    let lookback = settings.period.saturating_mul(3);
    let query = Query {
        since: Some(through.saturating_sub(lookback).unwrap_or(Timestamp::MIN)),
        until: Some(through),
        namespace: Some(settings.namespace.to_string()),
        environment: Some(settings.environment.to_string()),
        limit: Some(NonZero::<u32>::MAX),
        metric: Some("collection.success".to_owned()),
        ..Query::default()
    };
    let attempts = telemetry.series(&query, through).await?.records;
    let observed = |name, source, expected: &BTreeSet<String>| {
        let mut observed = attempts.iter().filter_map(|series| {
            let subject = series.resource.get(name)?.as_str()?;
            expected.contains(subject).then_some((subject, series))
        });
        let present = observed.clone().filter_map(|(subject, series)| (series.resource.get("collection.source")?.as_str()? == source).then_some(subject));
        present.collect::<BTreeSet<_>>().len() == expected.len() && observed.all(|(_, series)| series.samples.last().and_then(|sample| sample.value) == Some(1.0))
    };
    let covered = observed(HOST_NAME, "host", &sources.hosts) && observed("collection.target", "prometheus", &sources.scrapes);
    let judged = stream::iter(metrics).then(|metric| metric.evaluate(sources, store, telemetry, (&definition, &query), settings.period, through)).collect::<Vec<_>>().await;
    let (readings, failures): (Vec<_>, Vec<_>) = judged.into_iter().partition_result();
    let healthy = covered && failures.is_empty();
    let observations = readings
        .into_iter()
        .flatten()
        .map(|mut reading| {
            reading.firing = reading.firing.filter(|firing| *firing || healthy);
            reading
        })
        .collect();
    let complete = if healthy { rules.clone() } else { BTreeSet::new() };
    store.observe(&definition, Evaluation { rules, observations, complete }, through, destinations).await?;
    DeploymentError::all(failures)?;
    Ok(healthy)
}

impl Metric<'_> {
    async fn evaluate(
        &self,
        sources: &Measurements,
        store: &MonitoringStore,
        telemetry: &TelemetryStore,
        (definition, query): (&str, &Query),
        period: Duration,
        through: Timestamp,
    ) -> Result<Vec<Observation>, DeploymentError> {
        let lookback = match self.reading {
            Reading::Value => self.rule.period(),
            Reading::Rate => self.rule.period().saturating_add(period.saturating_mul(2)),
            Reading::Increase(window) => self.rule.period().max(window.saturating_add(period)),
        };
        let beginning = through.saturating_sub(lookback).unwrap_or(Timestamp::MIN);
        let query = Query { since: Some(beginning), service: self.service.map(str::to_owned), metric: Some(self.name.to_owned()), step: Some(SignedDuration::from_nanos(1)), ..query.clone() };
        let mut series = telemetry.series(&query, through).await?.records;
        if self.managed && self.name == SYSTEM_FILESYSTEM_UTILIZATION {
            series.retain(|series| series.attributes.get(SYSTEM_FILESYSTEM_MODE).and_then(serde_json::Value::as_str) != Some("ro"));
        }
        let value: fn(&Sample) -> Option<f64> = match self.reading {
            Reading::Value | Reading::Increase(_) => |sample| sample.value,
            Reading::Rate => |sample: &Sample| sample.rate,
        };
        if let (Reading::Increase(window), Bound::Above { limit, fresh_for }) = (self.reading, self.rule.bound) {
            series.iter_mut().for_each(|held| growth(held, window, through, limit, fresh_for));
        }
        let judged = store.thresholds(definition, &self.rule, &series, value, through).await?;
        let retained = judged.into_iter().filter(|alert| {
            let labels = &alert.subject;
            alert.matches_metric(self.name, self.service)
                && labels.get(HOST_NAME).is_none_or(|host| sources.hosts.contains(host))
                && labels.get("collection.target").is_none_or(|target| sources.scrapes.contains(target))
        });
        Ok(retained.map(|alert| Observation::from_alert(alert, self.severity)).collect::<Result<_, _>>()?)
    }
}

fn growth(series: &mut StoredSeries, period: Duration, through: Timestamp, limit: f64, fresh_for: Duration) {
    let before = through.saturating_sub(period).unwrap_or(Timestamp::MIN);
    let readings = series.samples.iter().filter_map(|sample| Some((*sample, sample.value?)));
    let baseline = readings.clone().next().is_some_and(|(sample, _)| sample.at <= before);
    let increases = readings.tuple_windows::<(_, _)>().filter(|(_, (sample, _))| sample.at >= before);
    let changed = increases.map(|((prior, last), (sample, count))| {
        let increase = if count < last { count } else { count - last };
        let known = if prior.at >= before { increase } else { 0.0 };
        (sample, known, increase, sample.at.duration_since(prior.at).unsigned_abs() <= fresh_for)
    });
    let latest = changed.reduce(|(_, known, total, covered), (sample, count, increase, fresh)| (sample, known + count, total + increase, covered && fresh));
    series.samples = latest
        .into_iter()
        .filter_map(|(sample, known, total, covered)| (known > limit || baseline && covered && total <= limit).then_some(Sample { value: Some(known), rate: None, ..sample }))
        .collect();
}

async fn routes(run: &Run, settings: &Settings, store: &MonitoringStore, destinations: &[Destination<'_>]) -> Result<(), DeploymentError> {
    let through = Timestamp::now();
    let definition = settings.definition("routes");
    let unreachable = settings.rule(DefaultAlert::RouteUnreachable);
    let expiring = settings.collection.is_none().then(|| settings.rule(DefaultAlert::CertificateExpiring)).flatten();
    let rules = unreachable.iter().chain(&expiring).cloned().collect::<BTreeSet<_>>();
    let checking = stream::iter(&settings.routes).map(async |Route { endpoint, target }| {
        let address = endpoint.as_str();
        let identity = ProbeIdentity { namespace: settings.namespace.as_ref(), environment: settings.environment.as_ref(), name: address, location: settings.machine.as_ref() };
        let request = HttpRequest { answer_limit: 0, expected: StatusCode::OK..=StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, ..HttpRequest::from(endpoint.clone()) };
        let checked = Probe::new(identity, Target::Http(request), &[], settings.period)?.timeout(NOTIFY_TIMEOUT).check().await;
        store.record_check(&checked).await?;
        let subject = BTreeMap::from([("endpoint".to_owned(), address.to_owned()), ("location".to_owned(), settings.machine.to_string()), ("target".to_owned(), target.to_string())]);
        let availability = unreachable.iter().map(|rule| Observation {
            rule: rule.clone(),
            subject: subject.clone(),
            firing: Some(checked.failure.is_some()),
            severity: Severity::Critical,
            evidence: json!(checked),
        });
        let certificate = expiring.iter().filter(|_| endpoint.scheme() == "https").map(|rule| {
            let firing = checked.certificate_expires.map(|until| until.duration_since(checked.started) <= SignedDuration::from_hours(14 * 24));
            Observation { rule: rule.clone(), subject: subject.clone(), firing, severity: Severity::Warning, evidence: json!(checked) }
        });
        Ok::<_, DeploymentError>(availability.chain(certificate).collect::<Vec<_>>())
    });
    let checked = checking.buffered(run.parallel.get()).collect::<Vec<_>>().await;
    let (readings, failures): (Vec<_>, Vec<_>) = checked.into_iter().partition_result();
    let observations = readings.into_iter().flatten().collect();
    let complete = if failures.is_empty() { rules.clone() } else { BTreeSet::new() };
    store.observe(&definition, Evaluation { rules, complete, observations }, through, destinations).await?;
    DeploymentError::all(failures)
}

async fn probe_objective(
    settings: &Settings,
    store: &MonitoringStore,
    health: Option<&TelemetryStore>,
    held: &Objective,
    destinations: &[Destination<'_>],
    (identity, probe, model): (ProbeIdentity<'_>, Probe<'_>, ServiceLevelObjective),
) {
    let mut checks = pin!(probe.checks());
    let definition = format!("{}/{}", settings.definition("objectives"), held.name);
    while let Some(check) = checks.next().await {
        let result = async {
            let through = Timestamp::now();
            store.record_check(&check).await?;
            let report = store.evaluate(identity, &model, through, through).await?;
            let rules = report.rules().map(str::to_owned).collect();
            let observations = report.alerts().zip(&held.alerts).map(|(alert, rate)| Observation::from_alert(alert, rate.severity)).collect::<Result<_, _>>()?;
            Ok::<_, DeploymentError>(store.observe(&definition, Evaluation { rules, observations, ..Evaluation::default() }, through, destinations).await?)
        }
        .await;
        let marked = settings
            .health
            .as_ref()
            .zip(health)
            .map(|(health, telemetry)| health.record(telemetry, settings, heartbeat::worker(&settings.machine, Some(&held.name)), Timestamp::now(), result.is_ok()));
        let result = crate::errors::both(result, OptionFuture::from(marked).await.transpose());
        if let Err(error) = result {
            tracing::warn!(objective = %held.name, %error, "objective evaluation failed");
        }
    }
}

async fn ping(client: &reqwest::Client, heartbeat: &Heartbeat) -> Result<(), DeploymentError> {
    let status = client.post(heartbeat.endpoint.as_ref().clone()).send().await.map_err(network)?.status();
    status.is_success().then_some(()).ok_or_else(|| DeploymentError::Reported(format!("the monitoring heartbeat receiver returned HTTP {status}")))
}

fn network(source: reqwest::Error) -> DeploymentError { DeploymentError::foreign(FailureClass::Unavailable, source.without_url()).during("contact the monitoring heartbeat receiver") }
