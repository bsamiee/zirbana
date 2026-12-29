use core::{num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use opentelemetry_semantic_conventions::attribute::{HOST_NAME, SYSTEM_FILESYSTEM_MODE};
use opentelemetry_semantic_conventions::metric::SYSTEM_FILESYSTEM_UTILIZATION;
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tokio::time::{MissedTickBehavior, interval};
use zirbana::monitoring::{DefaultAlert, Objective};
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, Evaluation, Rule, Severity};
use zirbana_monitoring::objectives::BurnRate;
use zirbana_monitoring::probes::{HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::{Destination, MetricRule, Reading, StoreError};
use zirbana_monitoring::thresholds::{Limit, Side, Threshold};
use zirbana_monitoring::{InvalidSetting, MonitoringStore, Probe, ServiceLevelObjective};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::storage::{Query, SeriesFilter, StoredSeries, TelemetryStore};

use super::heartbeat::{self, Reporter};
use super::{Measurements, NOTIFY_TIMEOUT, Route, Settings};
use crate::errors::both;
use crate::{DeploymentError, host::Run};

// --- [VALUES] --------------------------------------------------------------------------

const CERTIFICATE_NOTICE: SignedDuration = SignedDuration::from_hours(14 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

struct ObjectiveProbe<'settings> {
    definition: String,
    worker: String,
    identity: ProbeIdentity<'settings>,
    probe: Probe<'settings>,
    objective: ServiceLevelObjective,
}

impl ObjectiveProbe<'_> {
    async fn watch(self, store: &MonitoringStore, reporter: &Reporter<'_>, destinations: &[Destination<'_>]) {
        let Self { definition, worker, identity, probe, objective } = self;
        let mut checks = pin!(probe.checks());
        while let Some(check) = checks.next().await {
            let evaluated = async {
                let through = Timestamp::now();
                store.record_check(&check).await?;
                let report = store.evaluate(identity, &objective, through, through).await?;
                store.observe(&definition, &report.evaluation(), through, destinations).await
            }
            .await;
            let reported = reporter.record(worker.clone(), Timestamp::now(), evaluated.is_ok()).await;
            if let Err(error) = both(evaluated.map_err(DeploymentError::from), reported) {
                tracing::warn!(%definition, %error, "objective evaluation failed");
            }
        }
    }
}

// --- [SETTINGS]

impl Settings {
    fn scope(&self) -> String { format!("{}/{}", self.namespace, self.environment) }

    fn definition(&self, category: &str) -> String { format!("{}/{}/{category}", self.scope(), self.machine) }

    fn rule(&self, default: DefaultAlert) -> Option<String> { super::rule(Some(&self.disabled), &self.rules, default) }

    fn origin(&self) -> ServiceIdentity { ServiceIdentity { namespace: Some(self.namespace.to_string()), environment: Some(self.environment.to_string()), ..ServiceIdentity::default() } }

    fn probe_identity<'settings>(&'settings self, name: &'settings str) -> ProbeIdentity<'settings> {
        ProbeIdentity { namespace: self.namespace.as_ref(), environment: self.environment.as_ref(), name, location: self.machine.as_ref() }
    }

    fn metrics(&self) -> Result<Vec<(MetricRule, ServiceIdentity)>, InvalidSetting> {
        let (fresh_for, window) = (self.period.saturating_mul(3), self.period.saturating_mul(5));
        let instant = Duration::ZERO;
        let defaults = [
            (DefaultAlert::DiskFull, Severity::Warning, SYSTEM_FILESYSTEM_UTILIZATION, Reading::Value, Side::Above, 0.9, self.period),
            (DefaultAlert::RelayStuck, Severity::Error, "queue.outbox.oldest_pending", Reading::Value, Side::Above, window.as_secs_f64(), instant),
            (DefaultAlert::RestartLoop, Severity::Error, "container.restarts", Reading::Increase(window), Side::Above, 2.0, instant),
            (DefaultAlert::RestartLoop, Severity::Error, "daemon.restarts", Reading::Increase(window), Side::Above, 2.0, instant),
            (DefaultAlert::DatabaseUnreachable, Severity::Critical, "postgres.up", Reading::Value, Side::Below, 0.5, instant),
            (DefaultAlert::CertificateExpiring, Severity::Warning, "route.certificate.validity", Reading::Value, Side::Below, CERTIFICATE_NOTICE.as_secs_f64(), instant),
        ];
        let defaults = defaults.into_iter().filter_map(|(default, severity, metric, reading, side, limit, held)| {
            let name = self.rule(default)?;
            let except = [(SYSTEM_FILESYSTEM_MODE.to_owned(), "ro".to_owned())].into();
            let condition = Limit::new(side, limit, held, fresh_for).map(Threshold::Limit);
            Some(condition.map(|condition| (MetricRule { rule: Rule { name, severity, condition }, metric: metric.to_owned(), reading, except }, self.origin())))
        });
        let declared = self.rules.iter().map(|alert| {
            let reading = if alert.rate { Reading::Rate } else { Reading::Value };
            let metric = MetricRule { rule: Rule { severity: alert.severity, ..alert.rule.clone() }, metric: alert.metric.clone(), reading, .. };
            Ok((metric, ServiceIdentity { name: alert.service.as_ref().map(ToString::to_string), ..self.origin() }))
        });
        defaults.chain(declared).collect()
    }

    fn objective_probes(&self) -> Result<Vec<ObjectiveProbe<'_>>, InvalidSetting> {
        let probes = self.objectives.iter().map(|declared| {
            let identity = self.probe_identity(declared.name.as_ref());
            let probe = Probe::new(identity, Target::try_from(declared.endpoint.clone())?, &[], declared.every.into())?;
            Ok(ObjectiveProbe {
                definition: format!("{}/{}", self.definition("objectives"), declared.name),
                worker: heartbeat::worker(&self.machine, Some(&declared.name)),
                identity,
                probe: probe.timeout(declared.timeout.unwrap_or(declared.every).into()),
                objective: objective(declared)?,
            })
        });
        probes.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn objective(declared: &Objective) -> Result<ServiceLevelObjective, InvalidSetting> {
    let rules = declared.alerts.iter().map(|alert| Rule {
        name: alert.name.to_string(),
        severity: alert.severity,
        condition: BurnRate { budget: alert.budget, short: alert.short.into(), long: alert.long.into() },
    });
    ServiceLevelObjective::new(declared.name.to_string(), declared.target, declared.window.into(), declared.every.into(), rules)
}

pub(super) async fn evaluate(run: &Run, settings: &Settings, store: &MonitoringStore) -> Result<(), DeploymentError> {
    let started = Timestamp::now();
    store.retain_alerts(settings.retain).await?;
    store.retain_checks(settings.objectives.iter().map(|declared| Duration::from(declared.window)).fold(super::DEFAULT_RETENTION, Duration::max)).await?;
    store.retain_definitions(&settings.definition("objectives"), &settings.objectives.iter().map(|declared| declared.name.to_string()).collect(), started).await?;
    let client = &Client::builder().timeout(NOTIFY_TIMEOUT).redirect(Policy::none()).build().map_err(heartbeat::unreachable)?;
    let (metrics, probes) = (settings.metrics()?, settings.objective_probes()?);
    let collection = settings.collection.as_ref().map(|sources| (sources, TelemetryStore::new(&sources.database)));
    let (destinations, reporter) = (&settings.destinations(), &Reporter::new(settings));
    let (lifetime, scope) = (&run.unlimited(), &settings.scope());

    let evaluations = cycle(lifetime, settings.period, async || {
        let (measured, probed) = tokio::join!(measure(settings, store, collection.as_ref(), &metrics, destinations), routes(run, settings, store, destinations));
        let is_healthy = both(measured, probed).map(|(is_healthy, ())| is_healthy);
        let has_receivers = destinations.len() == settings.receivers.len();
        let reported = reporter.record(heartbeat::worker(&settings.machine, None), Timestamp::now(), has_receivers && matches!(is_healthy, Ok(true))).await;
        both(is_healthy, reported).map(drop)
    });
    let deliveries = destinations.iter().map(async |destination| {
        let mut reports = pin!(store.deliver_when_due(scope, destination).take_until(lifetime.interrupted()));
        while let Some(report) = reports.next().await {
            match report {
                Ok(report) => report.failures.iter().for_each(|failure| tracing::warn!(error = %failure, "alert delivery failed")),
                Err(error) => tracing::warn!(%error, receiver = destination.name, "alert delivery interrupted"),
            }
        }
    });
    let objectives = probes.into_iter().map(|probe| probe.watch(store, reporter, destinations));
    let heartbeats = reporter.report().map(|report| cycle(lifetime, report.policy.every.into(), async move || reporter.ping(report, client, started).await));
    tokio::join!(evaluations, join_all(deliveries), join_all(objectives), join_all(heartbeats));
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

// --- [METRICS]

async fn measure(
    settings: &Settings,
    store: &MonitoringStore,
    collection: Option<&(&Measurements, TelemetryStore)>,
    metrics: &[(MetricRule, ServiceIdentity)],
    destinations: &[Destination<'_>],
) -> Result<bool, DeploymentError> {
    let (definition, through) = (&settings.definition("metrics"), Timestamp::now());
    let Some((sources, telemetry)) = collection else {
        store.observe(definition, &Evaluation::<()>::default(), through, destinations).await?;
        return Ok(true);
    };
    let is_covered = sources.are_read(telemetry, settings, through).await?;
    let evaluated = stream::iter(metrics).then(async |(metric, origin)| store.evaluate_metric(definition, metric, telemetry, origin, through, through).await).collect::<Vec<_>>().await;
    let (alerts, failures): (Vec<_>, Vec<_>) = evaluated.into_iter().partition_result();
    let is_healthy = is_covered && failures.is_empty();
    let (coverage, least) = if is_healthy { (Coverage::default(), AlertState::Clear) } else { (Coverage::Except([BTreeMap::new()].into()), AlertState::Undetermined) };
    let alerts = alerts.into_iter().flatten().filter(|alert| sources.include(&alert.subject)).map(|alert| Alert { state: alert.state.max(least), ..alert }).collect();
    let rules = metrics.iter().map(|(metric, _)| metric.rule.name.clone()).collect();
    store.observe(definition, &Evaluation { rules, alerts, coverage }, through, destinations).await?;
    DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
    Ok(is_healthy)
}

impl Measurements {
    async fn are_read(&self, telemetry: &TelemetryStore, settings: &Settings, through: Timestamp) -> Result<bool, StoreError> {
        let query = Query {
            origin: settings.origin(),
            since: Some(through.saturating_sub(settings.period.saturating_mul(3)).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            limit: Some(NonZero::<u32>::MAX),
            ..Query::from(SeriesFilter { metric: Some("collection.success".to_owned()), ..SeriesFilter::default() })
        };
        let attempts = telemetry.read(&query, through).await?.records;
        let succeeded = |label, source, expected: &BTreeSet<String>| {
            expected.iter().all(|name| {
                let states = |series: &StoredSeries, key: &str, text: &str| series.resource.get(key).and_then(Value::as_str) == Some(text);
                let readings = || attempts.iter().filter(|series| states(series, label, name)).filter_map(|series| Some((series, series.samples.last()?)));
                let attempted = readings().filter(|(series, _)| states(series, "collection.source", source)).map(|(_, sample)| sample.at).max();
                attempted.is_some_and(|at| readings().filter(|(_, sample)| sample.at >= at).all(|(_, sample)| sample.value == Some(1.0)))
            })
        };
        Ok(succeeded(HOST_NAME, "host", &self.hosts) && succeeded("collection.target", "prometheus", &self.scrapes))
    }

    fn include(&self, subject: &BTreeMap<String, String>) -> bool {
        subject.get(HOST_NAME).is_none_or(|host| self.hosts.contains(host)) && subject.get("collection.target").is_none_or(|target| self.scrapes.contains(target))
    }
}

// --- [ROUTES]

async fn routes(run: &Run, settings: &Settings, store: &MonitoringStore, destinations: &[Destination<'_>]) -> Result<(), DeploymentError> {
    let through = Timestamp::now();
    let unreachable = settings.rule(DefaultAlert::RouteUnreachable);
    let expiring = settings.collection.is_none().then(|| settings.rule(DefaultAlert::CertificateExpiring)).flatten();
    let checking = stream::iter(&settings.routes).map(async |Route { endpoint, target }| {
        let request = HttpRequest { answer_limit: 0, expected: StatusCode::OK..=StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, ..HttpRequest::from(endpoint.clone()) };
        let check = Probe::new(settings.probe_identity(endpoint.as_str()), Target::Http(request), &[], settings.period)?.timeout(NOTIFY_TIMEOUT).check().await;
        store.record_check(&check).await?;
        let subject = BTreeMap::from([("endpoint", endpoint.to_string()), ("location", settings.machine.to_string()), ("target", target.to_string())].map(|(label, value)| (label.to_owned(), value)));
        let expiry = check.certificate_expires.map_or(AlertState::Undetermined, |expiry| (expiry.duration_since(check.started) <= CERTIFICATE_NOTICE).into());
        let expiring = expiring.iter().filter(|_| endpoint.scheme() == "https").map(|rule| (rule, expiry, Severity::Warning));
        let judged = unreachable.iter().map(|rule| (rule, check.failure.is_some().into(), Severity::Critical)).chain(expiring);
        Ok::<_, DeploymentError>(judged.map(|(rule, state, severity)| Alert { rule: rule.clone(), subject: subject.clone(), state, severity, evidence: json!(check) }).collect::<Vec<_>>())
    });
    let checked = checking.buffered(run.parallel.get()).collect::<Vec<_>>().await;
    let (alerts, failures): (Vec<_>, Vec<_>) = checked.into_iter().partition_result();
    let coverage = Coverage::Except(failures.iter().map(|_| BTreeMap::new()).collect());
    let evaluation = Evaluation { rules: unreachable.iter().chain(&expiring).cloned().collect(), alerts: alerts.into_iter().flatten().collect(), coverage };
    store.observe(&settings.definition("routes"), &evaluation, through, destinations).await?;
    DeploymentError::all(failures)
}
