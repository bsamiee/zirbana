use core::{fmt::Display, iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::stream::{self, Stream, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_semantic_conventions::attribute::{HOST_NAME, SYSTEM_FILESYSTEM_MODE};
use opentelemetry_semantic_conventions::metric::SYSTEM_FILESYSTEM_UTILIZATION;
use reqwest::{Client, StatusCode, redirect::Policy};
use serde_json::{Value, json};
use tokio::time::{Instant, MissedTickBehavior, interval};
use zirbana::monitoring::DefaultAlert;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, Evaluation, Occurrence, Rule, Severity};
use zirbana_monitoring::probes::{CheckResult, HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::StoreError;
use zirbana_monitoring::thresholds::{Limit, MetricRule, Reading, Side, Threshold, ThresholdState};
use zirbana_monitoring::{InvalidSetting, Probe};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::storage::{Query, Sample, SeriesFilter, StoredSeries, TelemetryStore};

use super::heartbeat::{self, EVALUATION, Machines};
use super::turns::{RENEWAL, Turn, Turns};
use super::{Measurements, Monitor, NOTIFY_TIMEOUT, Question, ROUTES, Route};
use crate::errors::both;
use crate::observation::FRESH_PERIODS;
use crate::observation::service::Settings;
use crate::plan::inventory::each;
use crate::{DeploymentError, host::Run};

// --- [VALUES] --------------------------------------------------------------------------

const CERTIFICATE_REMAINING: f64 = 1.0 / 6.0;
const SILENT_PERIODS: u32 = 5;
const SOURCE: &str = "collection.source";
const TARGET: &str = "collection.target";
const WATCH: &str = "monitor";

// --- [TYPES] ---------------------------------------------------------------------------

struct Attempts(Vec<StoredSeries>);

#[derive(Clone, Copy)]
pub(super) enum Absence {
    Off,
    Silent { is_reached: bool },
}

#[derive(Clone, Copy)]
enum Source<'name> {
    Host(&'name str),
    Scrape(&'name str),
}

impl<'settings> Monitor<'settings> {
    // --- [RULES]

    pub(super) fn scope(&self) -> String { format!("{}/{}", self.settings.backend, self.settings.environment) }

    pub(super) fn definition(&self, category: impl Display) -> String { format!("{}/{WATCH}/{category}", self.scope()) }

    pub(super) fn rule(&self, default: DefaultAlert) -> Option<String> { super::rule(Some(&self.alerting.disabled), &self.alerting.rules, default) }

    pub(super) fn origin(&self) -> ServiceIdentity {
        ServiceIdentity { namespace: Some(self.settings.backend.to_string()), environment: Some(self.settings.environment.to_string()), ..ServiceIdentity::default() }
    }

    pub(super) fn probe_identity(&self, name: &'settings str) -> ProbeIdentity<'settings> {
        ProbeIdentity { namespace: self.settings.backend.as_ref(), environment: self.settings.environment.as_ref(), name, location: self.settings.host.as_ref() }
    }

    fn metrics(&self) -> Result<Vec<(MetricRule, ServiceIdentity)>, InvalidSetting> {
        let period = self.settings.period;
        let (fresh_for, window) = (period.saturating_mul(FRESH_PERIODS), period.saturating_mul(SILENT_PERIODS));
        let instant = Duration::ZERO;
        let defaults = [
            (DefaultAlert::DiskFull, Severity::Warning, SYSTEM_FILESYSTEM_UTILIZATION, Reading::Value, Side::Above, 0.9, period),
            (DefaultAlert::RelayStuck, Severity::Error, "queue.outbox.oldest_pending", Reading::Value, Side::Above, window.as_secs_f64(), instant),
            (DefaultAlert::RestartLoop, Severity::Error, "container.restarts", Reading::Increase, Side::Above, 2.0, window),
            (DefaultAlert::RestartLoop, Severity::Error, "daemon.restarts", Reading::Increase, Side::Above, 2.0, window),
            (DefaultAlert::DatabaseUnreachable, Severity::Critical, "postgres.up", Reading::Value, Side::Below, 0.5, instant),
            (DefaultAlert::CertificateExpiring, Severity::Warning, "route.certificate.remaining", Reading::Value, Side::Below, CERTIFICATE_REMAINING, instant),
        ];
        let archived =
            |objective: Duration| (DefaultAlert::RecoveryPointLate, Severity::Error, "postgresql.archiver.recovery_point.age", Reading::Value, Side::Above, objective.as_secs_f64(), instant);
        let defaults = defaults.into_iter().chain(self.alerting.recovery_point.map(archived)).filter_map(|(default, severity, metric, reading, side, limit, held)| {
            let name = self.rule(default)?;
            let except = [(SYSTEM_FILESYSTEM_MODE.to_owned(), "ro".to_owned())].into();
            let condition = Limit::new(side, limit, held, fresh_for).map(Threshold::Limit);
            Some(condition.map(|condition| (MetricRule { rule: Rule { name, severity, condition }, metric: metric.to_owned(), reading, except }, self.origin())))
        });
        let origin = self.origin();
        defaults.chain(self.alerting.rules.iter().map(|alert| Ok(super::metric(alert, &origin)))).collect()
    }

    // --- [EVALUATIONS]

    pub(super) async fn watch(&self, run: &Run) -> Result<(), DeploymentError> {
        let Self { settings, alerting, alerts, receivers, .. } = self;
        let (started, scope) = (Timestamp::now(), &self.scope());
        alerts.retain_alerts(alerting.retain).await?;
        alerts.retain_checks(alerting.objectives.iter().map(|declared| Duration::from(declared.window)).fold(super::DEFAULT_RETENTION, Duration::max)).await?;
        alerts.retain_definitions(&format!("{scope}/{WATCH}"), &alerting.definitions.iter().map(|category| self.definition(category)).collect(), started).await?;
        let client = &Client::builder().timeout(NOTIFY_TIMEOUT).redirect(Policy::none()).build().map_err(heartbeat::unreachable)?;
        let (metrics, objectives) = (self.metrics()?, self.objectives()?);
        let turns = &Turns::default();
        self.renew(turns, client).await?;

        let cycle = |turn, period| turns.during(turn, move || ticks(period));
        let renewals = repeated(cycle(Turn::Always, RENEWAL), async |_| self.renew(turns, client).await);
        let evaluations = repeated(cycle(Turn::Judging, settings.period), async |_| self.judge(&metrics, started).await);
        let routes = repeated(cycle(Turn::Probing, settings.period), async |_| self.routes(run).await);
        let deliveries = receivers.iter().map(async |receiver| {
            let mut reports = pin!(alerts.deliver_when_due(scope, receiver));
            while let Some(report) = reports.next().await {
                match report {
                    Ok(report) => {
                        report.resent.iter().for_each(|resend| tracing::warn!("{resend}"));
                        report.failures.iter().for_each(|failure| tracing::warn!(error = %failure, "alert delivery failed"));
                    }
                    Err(error) => tracing::warn!(%error, receiver = receiver.name(), "alert delivery interrupted"),
                }
            }
        });
        let objectives = objectives.into_iter().map(|objective| objective.watch(self, turns));
        let heartbeats = alerting.report.iter().map(|report| repeated(cycle(Turn::Judging, report.policy.every.into()), async move |_| self.ping(report, client, started).await));
        tokio::join!(renewals, evaluations, routes, join_all(deliveries), join_all(objectives), join_all(heartbeats));
        Ok(())
    }

    async fn judge(&self, metrics: &[(MetricRule, ServiceIdentity)], started: Timestamp) -> Result<(), DeploymentError> {
        let Self { alerting, receivers, .. } = self;
        let measured = OptionFuture::from(alerting.measurements.as_ref().map(|sources| self.measure(sources, metrics, started))).await.unwrap_or(Ok(true));
        let unaccepted = self.merging().unaccepted(receivers, alerting.accept_within, Timestamp::now()).await.map_err(DeploymentError::from);
        let unheard = unaccepted.map(|alerts| {
            alerts.iter().for_each(|Occurrence { id, alert, .. }| tracing::warn!(occurrence = %id, rule = %alert.rule, "no receiver accepted this alert"));
            !alerts.is_empty()
        });
        let is_healthy = both(measured, unheard).map(|(is_healthy, is_unheard)| is_healthy && !is_unheard);
        let has_receivers = receivers.len() == alerting.receivers.len();
        let reported = self.report(EVALUATION.to_owned(), Timestamp::now(), has_receivers && matches!(is_healthy, Ok(true))).await;
        both(is_healthy, reported).map(drop)
    }

    async fn measure(&self, measurements: &Measurements, metrics: &[(MetricRule, ServiceIdentity)], started: Timestamp) -> Result<bool, DeploymentError> {
        let Self { settings: Settings { host, period, database, .. }, alerts: store, observations, receivers, .. } = self;
        let (through, own): (_, &str) = (Timestamp::now(), host.as_ref());
        let attempts = measurements.attempts(observations, self.origin(), *period, through).await?;
        let fresh = self.fresh(through);

        let definition = self.definition("metrics");
        let evaluated = stream::iter(metrics).then(async |(metric, origin)| store.evaluate_metric(&definition, metric, observations, origin, through, through).await).collect::<Vec<_>>().await;
        let (alerts, failures): (Vec<_>, Vec<_>) = evaluated.into_iter().partition_result();
        let unread = measurements.sources().flat_map(|source| attempts.unread(source, fresh)).chain(failures.iter().map(|_| BTreeMap::new())).collect();
        let coverage = Coverage::Except(unread);
        let is_judged = |alert: &Alert<_>| measurements.include(&alert.subject) && !(is_absence(alert) && coverage.is_unread(&alert.subject));
        let alerts = alerts.into_iter().flatten().filter(is_judged).collect();
        let rules = metrics.iter().map(|(metric, _)| metric.rule.name.clone()).collect();
        store.observe(&definition, &Evaluation { rules, alerts, coverage }, through, receivers).await?;

        let machines = Machines::read(database, fresh).await?;
        let rules = [(DefaultAlert::MachineSilent, Severity::Error, false), (DefaultAlert::CollectionLate, Severity::Warning, true)];
        let rules = rules.into_iter().filter_map(|(default, severity, is_reached)| Some((self.rule(default)?, severity, is_reached))).collect_vec();
        let others = measurements.hosts.iter().filter(|host| host.as_str() != own);
        let alerts = others.cartesian_product(&rules).map(|(host, (rule, severity, is_reached))| {
            let (source, last_off) = (Source::Host(host), machines.last_off(host));
            let latest = attempts.latest(source);
            let is_concerned = !machines.is_off(host, latest) && machines.reached.contains(host.as_str()) == *is_reached;
            let state = if is_concerned { attempts.silence(source, *period, last_off.map_or(started, |at| at.max(started)), through) } else { AlertState::Clear };
            let evidence = json!({ "latest": latest, "period": period, "recovery": machines.waiting.get(host.as_str()) });
            Alert { rule: rule.clone(), subject: source.subject(), state, severity: *severity, since: latest.max(last_off), evidence }
        });
        let silences = Evaluation { alerts: alerts.collect(), rules: rules.iter().map(|(rule, ..)| rule.clone()).collect(), coverage: Coverage::default() };
        store.observe(&self.definition("machines"), &silences, through, receivers).await?;

        let excused = self.excused(through).await?;
        let is_read = measurements.sources().all(|source| matches!(source, Source::Host(host) if excused.contains(host)) || attempts.unread(source, fresh).is_empty());
        let is_healthy = is_read && failures.is_empty();
        DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
        Ok(is_healthy)
    }

    fn fresh(&self, through: Timestamp) -> Timestamp { through.saturating_sub(self.settings.period.saturating_mul(FRESH_PERIODS)).unwrap_or(Timestamp::MIN) }

    pub(super) async fn absent(&self, through: Timestamp) -> Result<BTreeMap<&str, Absence>, DeploymentError> {
        let Some(measurements) = &self.alerting.measurements else { return Ok(BTreeMap::new()) };
        let (own, fresh): (&str, _) = (self.settings.host.as_ref(), self.fresh(through));
        let attempts = measurements.attempts(&self.observations, self.origin(), self.settings.period, through).await?;
        let machines = Machines::read(&self.settings.database, fresh).await?;
        let absent = measurements.hosts.iter().map(String::as_str).filter(|host| *host != own).filter_map(|host| {
            let latest = attempts.latest(Source::Host(host));
            let is_reached = machines.reached.contains(host);
            let silent = || latest.is_none_or(|at| at < fresh).then_some(Absence::Silent { is_reached });
            Some((host, if machines.is_off(host, latest) { Absence::Off } else { silent()? }))
        });
        Ok(absent.collect())
    }

    pub(super) async fn excused(&self, through: Timestamp) -> Result<BTreeSet<&str>, DeploymentError> {
        let is_excused = |absence: &Absence| match absence {
            Absence::Off => true,
            Absence::Silent { is_reached } => self.rule(if *is_reached { DefaultAlert::CollectionLate } else { DefaultAlert::MachineSilent }).is_some(),
        };
        Ok(self.absent(through).await?.into_iter().filter(|(_, absence)| is_excused(absence)).map(|(host, _)| host).collect())
    }

    async fn routes(&self, run: &Run) -> Result<(), DeploymentError> {
        if self.alerting.routes.is_empty() {
            return Ok(());
        }
        let through = Timestamp::now();
        let unreachable = self.rule(DefaultAlert::RouteUnreachable);
        let expiring = self.alerting.measurements.is_none().then(|| self.rule(DefaultAlert::CertificateExpiring)).flatten();
        let checked = each(&self.alerting.routes, run.parallel, async |Route { endpoint, target, question }| {
            let asked = match question {
                Question::Page => Target::Http(HttpRequest { answer_limit: 0, expected: StatusCode::OK..=StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, ..HttpRequest::from(endpoint.clone()) }),
                Question::Health { service } => Target::Grpc { endpoint: endpoint.clone(), service: service.clone() },
            };
            let check = Probe::new(self.probe_identity(endpoint.as_str()), asked, &[], self.settings.period)?.timeout(NOTIFY_TIMEOUT).check().await;
            self.alerts.record_checks(check.probe, &[CheckResult::from(&check)]).await?;
            let subject = BTreeMap::from([("endpoint", endpoint.to_string()), ("target", target.to_string())].map(|(label, value)| (label.to_owned(), value)));
            let expiry = check.certificate.map_or(AlertState::Undetermined, |validity| (validity.left(check.started) < CERTIFICATE_REMAINING).into());
            let expiring = expiring.iter().filter(|_| endpoint.scheme() == "https").map(|rule| (rule, expiry, Severity::Warning));
            let judged = unreachable.iter().map(|rule| (rule, check.failure.is_some().into(), Severity::Critical)).chain(expiring);
            Ok::<_, DeploymentError>(
                judged.map(|(rule, state, severity)| Alert { rule: rule.clone(), subject: subject.clone(), state, severity, since: None, evidence: json!(check) }).collect::<Vec<_>>(),
            )
        });
        let (alerts, failures): (Vec<_>, Vec<_>) = checked.await.into_iter().partition_result();
        let coverage = Coverage::Except(failures.iter().map(|_| BTreeMap::new()).collect());
        let evaluation = Evaluation { rules: unreachable.iter().chain(&expiring).cloned().collect(), alerts: alerts.into_iter().flatten().collect(), coverage };
        let probed = both(self.conclude(ROUTES, &evaluation, through).await, DeploymentError::all(failures));
        let reported = self.report(ROUTES.to_owned(), Timestamp::now(), probed.is_ok()).await;
        both(probed, reported).map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn ticks(period: Duration) -> impl Stream<Item = Instant> {
    let mut clock = interval(period);
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    stream::poll_fn(move |context| clock.poll_tick(context).map(Some))
}

pub(super) async fn repeated<Event>(events: impl Stream<Item = Event>, mut work: impl AsyncFnMut(Event) -> Result<(), DeploymentError>) {
    let mut events = pin!(events);
    while let Some(event) = events.next().await {
        if let Err(error) = work(event).await {
            tracing::warn!(error = %error, "monitoring evaluation failed");
        }
    }
}

// --- [METRICS]

const fn is_absence(alert: &Alert<ThresholdState>) -> bool { matches!(alert.evidence.threshold, Threshold::Absent { .. }) }

impl Measurements {
    fn sources(&self) -> impl Iterator<Item = Source<'_>> { iter::chain(self.hosts.iter().map(|host| Source::Host(host)), self.scrapes.iter().map(|target| Source::Scrape(target))) }

    async fn attempts(&self, telemetry: &TelemetryStore, origin: ServiceIdentity, period: Duration, through: Timestamp) -> Result<Attempts, StoreError> {
        let query = Query {
            origin,
            since: Some(through.saturating_sub(period.saturating_mul(FRESH_PERIODS + SILENT_PERIODS)).unwrap_or(Timestamp::MIN)),
            until: Some(through),
            limit: Some(NonZero::<u32>::MAX),
            ..Query::from(SeriesFilter { metric: Some("collection.success".to_owned()), ..SeriesFilter::default() })
        };
        Ok(Attempts(telemetry.read(&query, through).await?.records))
    }

    fn include(&self, subject: &BTreeMap<String, String>) -> bool {
        subject.get(HOST_NAME).is_none_or(|host| self.hosts.contains(host)) && subject.get(TARGET).is_none_or(|target| self.scrapes.contains(target))
    }
}

impl Source<'_> {
    const fn label(self) -> &'static str {
        match self {
            Self::Host(_) => HOST_NAME,
            Self::Scrape(_) => TARGET,
        }
    }

    fn subject(self) -> BTreeMap<String, String> {
        let (Self::Host(name) | Self::Scrape(name)) = self;
        BTreeMap::from([(self.label().to_owned(), name.to_owned())])
    }

    fn readings(self, attempts: &Attempts) -> impl Iterator<Item = (&StoredSeries, &Sample)> {
        let (Self::Host(name) | Self::Scrape(name)) = self;
        attempts.0.iter().filter(move |series| states(series, self.label(), name)).filter_map(|series| Some((series, series.samples.last()?)))
    }
}

impl Attempts {
    fn latest(&self, source: Source<'_>) -> Option<Timestamp> {
        let marker = match source {
            Source::Host(_) => "host",
            Source::Scrape(_) => "prometheus",
        };
        source.readings(self).filter(|(series, _)| states(series, SOURCE, marker)).map(|(_, sample)| sample.at).max()
    }

    fn unread(&self, source: Source<'_>, fresh: Timestamp) -> BTreeSet<BTreeMap<String, String>> {
        let Some(attempted) = self.latest(source).filter(|at| *at >= fresh) else { return BTreeSet::from([source.subject()]) };
        let failed = source.readings(self).filter(|(_, sample)| sample.at >= attempted && sample.value != Some(1.0));
        let subjects = failed.map(|(series, _)| match source {
            Source::Host(_) => series.subject().into_iter().filter(|(label, _)| label != SOURCE && !label.starts_with("metric")).collect(),
            Source::Scrape(_) => source.subject(),
        });
        subjects.collect()
    }

    fn silence(&self, source: Source<'_>, period: Duration, counted: Timestamp, through: Timestamp) -> AlertState {
        let latest = self.latest(source);
        let age = |since: Timestamp| Duration::try_from(through.duration_since(since)).unwrap_or_default();
        AlertState::decided(age(latest.map_or(counted, |at| at.max(counted))) >= period.saturating_mul(SILENT_PERIODS), latest.is_none_or(|at| age(at) > period.saturating_mul(FRESH_PERIODS)))
    }
}

fn states(series: &StoredSeries, key: &str, text: &str) -> bool { series.resource.get(key).and_then(Value::as_str) == Some(text) }
