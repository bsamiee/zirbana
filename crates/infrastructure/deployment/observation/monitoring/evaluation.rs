use core::{fmt::Display, iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::stream::{Stream, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_semantic_conventions::attribute::{HOST_NAME, SYSTEM_FILESYSTEM_MODE};
use opentelemetry_semantic_conventions::metric::SYSTEM_FILESYSTEM_UTILIZATION;
use reqwest::{Client, StatusCode, redirect::Policy};
use serde::Serialize;
use zirbana::monitoring::DefaultAlert;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, Evaluation, Occurrence, Rule};
use zirbana_monitoring::probes::{HttpRequest, ProbeIdentity, Target};
use zirbana_monitoring::storage::RetentionSubject;
use zirbana_monitoring::thresholds::{Limit, MetricRule, Reading, Side, Threshold, ThresholdState};
use zirbana_monitoring::{InvalidSetting, Probe};
use zirbana_provisioning::record::Waiting;
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::storage::{Query, Sample, SeriesFilter, StoredSeries};

use super::heartbeat::{self, EVALUATION, Machines};
use super::roles::Turn;
use super::turns::{RENEWAL, Turns};
use super::{DEFAULT_RETENTION, Measurements, Monitor, NOTIFY_TIMEOUT, Question, ROUTES, Route, evaluation, raised};
use crate::DeploymentError;
use crate::errors::both;
use crate::host::{Run, each};
use crate::observation::metrics::machine_service;
use crate::observation::{FRESH_PERIODS, Source, before, ticks};

// --- [VALUES] --------------------------------------------------------------------------

const CERTIFICATE_REMAINING: f64 = 1.0 / 6.0;
const SILENT_PERIODS: u32 = 5;
const TARGET: &str = "collection.target";
const WATCH: &str = "monitor";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Subject<'name> {
    label: &'static str,
    name: &'name str,
    source: Source,
}

impl Subject<'_> {
    fn labels(self) -> BTreeMap<String, String> { BTreeMap::from([(self.label.to_owned(), self.name.to_owned())]) }
}

struct Contact<'monitor> {
    measurements: &'monitor Measurements,
    attempts: Vec<StoredSeries>,
    machines: Machines,
    period: Duration,
    through: Timestamp,
}

impl Contact<'_> {
    fn subjects(&self) -> impl Iterator<Item = Subject<'_>> {
        let hosts = self.measurements.hosts.iter().map(|name| Subject { label: HOST_NAME, name, source: Source::Host });
        hosts.chain(self.measurements.scrapes.iter().map(|name| Subject { label: TARGET, name, source: Source::Prometheus }))
    }

    fn since(&self, periods: u32) -> Timestamp { before(self.through, self.period, periods) }

    fn readings(&self, subject: Subject<'_>) -> impl Iterator<Item = (&StoredSeries, &Sample)> {
        self.attempts.iter().filter(move |series| series.has(subject.label, subject.name)).filter_map(|series| Some((series, series.samples.last()?)))
    }

    fn latest(&self, subject: Subject<'_>) -> Option<Timestamp> { self.readings(subject).filter(|(series, _)| series.has(Source::LABEL, subject.source.into())).map(|(_, sample)| sample.at).max() }

    fn unread(&self, subject: Subject<'_>) -> BTreeSet<BTreeMap<String, String>> {
        let Some(attempted) = self.latest(subject).filter(|at| *at >= self.since(FRESH_PERIODS)) else { return BTreeSet::from([subject.labels()]) };
        let failed = self.readings(subject).filter(|(_, sample)| sample.at >= attempted && sample.value != Some(1.0));
        let of_series = |series: &StoredSeries| series.subject().into_iter().filter(|(label, _)| label != Source::LABEL && !label.starts_with("metric")).collect();
        failed.map(|(series, _)| if subject.source == Source::Host { of_series(series) } else { subject.labels() }).collect()
    }

    fn silence(&self, latest: Option<Timestamp>, counted: Timestamp) -> AlertState {
        let age = |since: Timestamp| Duration::try_from(self.through.duration_since(since)).unwrap_or_default();
        let is_silent = age(latest.map_or(counted, |at| at.max(counted))) >= self.period.saturating_mul(SILENT_PERIODS);
        AlertState::decided(is_silent, latest.is_none_or(|at| age(at) > self.period.saturating_mul(FRESH_PERIODS)))
    }

    fn absent(&self, own: &str) -> BTreeMap<String, Option<DefaultAlert>> {
        let others = self.subjects().filter(|subject| subject.source == Source::Host && subject.name != own);
        let absent = others.filter_map(|subject| {
            let (host, latest) = (subject.name, self.latest(subject));
            let silent = || latest.is_none_or(|at| at < self.since(FRESH_PERIODS)).then(|| self.machines.silence(host));
            Some((host.to_owned(), if self.machines.is_off(host, latest) { None } else { Some(silent()?) }))
        });
        absent.collect()
    }
}

#[derive(Serialize)]
struct Silence<'machines> {
    latest: Option<Timestamp>,
    period: Duration,
    recovery: Option<&'machines Waiting>,
}

impl<'settings> Monitor<'settings> {
    // --- [RULES]

    pub(super) fn scope(&self) -> String { format!("{}/{}", self.settings.backend, self.settings.environment) }

    pub(super) fn definition(&self, category: impl Display) -> String { format!("{}/{WATCH}/{category}", self.scope()) }

    pub(super) fn origin(&self) -> ServiceIdentity { machine_service(&self.settings.backend, &self.settings.environment, None) }

    pub(super) fn probe_identity(&self, name: &'settings str) -> ProbeIdentity<'settings> {
        ProbeIdentity { namespace: self.settings.backend.as_ref(), environment: self.settings.environment.as_ref(), name, location: self.settings.host.as_ref() }
    }

    fn metrics(&self) -> Result<Vec<MetricRule>, InvalidSetting> {
        let (period, origin) = (self.settings.period, self.origin());
        let (fresh_for, window, instant) = (period.saturating_mul(FRESH_PERIODS), period.saturating_mul(SILENT_PERIODS), Duration::ZERO);
        let defaults = [
            (DefaultAlert::DiskFull, SYSTEM_FILESYSTEM_UTILIZATION, Reading::Value, Side::Above, 0.9, period),
            (DefaultAlert::RelayStuck, "queue.outbox.oldest_pending", Reading::Value, Side::Above, window.as_secs_f64(), instant),
            (DefaultAlert::RestartLoop, "container.restarts", Reading::Increase, Side::Above, 2.0, window),
            (DefaultAlert::RestartLoop, "daemon.restarts", Reading::Increase, Side::Above, 2.0, window),
            (DefaultAlert::DatabaseUnreachable, "postgres.up", Reading::Value, Side::Below, 0.5, instant),
            (DefaultAlert::CertificateExpiring, "route.certificate.remaining", Reading::Value, Side::Below, CERTIFICATE_REMAINING, instant),
        ];
        let archived = |objective: Duration| (DefaultAlert::RecoveryPointLate, "postgresql.archiver.recovery_point.age", Reading::Value, Side::Above, objective.as_secs_f64(), instant);
        let defaults = defaults.into_iter().chain(self.alerting.recovery_point.map(archived)).filter(|(default, ..)| self.alerting.defaults.contains(default));
        let defaults = defaults.map(|(default, metric, reading, side, limit, held)| {
            let rule = Rule { name: default.to_string(), severity: default.severity(), condition: Threshold::Limit(Limit::new(side, limit, held, fresh_for)?) };
            Ok(MetricRule { rule, metric: metric.to_owned(), origin: origin.clone(), reading, except: [(SYSTEM_FILESYSTEM_MODE.to_owned(), "ro".to_owned())].into() })
        });
        defaults.chain(self.alerting.rules.iter().map(|alert| Ok(super::metric(alert, &origin)))).collect()
    }

    // --- [EVALUATIONS]

    pub(super) async fn watch(&self, run: &Run) -> Result<(), DeploymentError> {
        let Self { settings, alerting, alerts, receivers, .. } = self;
        let (started, scope) = (Timestamp::now(), &self.scope());
        let window = alerting.objectives.iter().map(|declared| Duration::from(declared.window)).fold(DEFAULT_RETENTION, Duration::max);
        alerts.retain([(RetentionSubject::Alerts, alerting.retain), (RetentionSubject::Checks, window)], started).await?;
        alerts.retain_definitions(&format!("{scope}/{WATCH}"), &alerting.definitions.iter().map(|category| self.definition(category)).collect(), started).await?;
        let client = &Client::builder().timeout(NOTIFY_TIMEOUT).redirect(Policy::none()).build().map_err(heartbeat::unreachable)?;
        let (metrics, objectives) = (self.metrics()?, self.objectives()?);
        let turns = &Turns::default();
        self.renew(turns, client).await?;

        let renewals = repeated(ticks(RENEWAL), async |_| self.renew(turns, client).await);
        let evaluations = repeated(turns.during(Turn::Judging, || ticks(settings.period)), async |_| self.judge(&metrics, started).await);
        let routes = repeated(turns.during(Turn::Probing, || ticks(settings.period)), async |_| self.routes(run).await);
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
        let heartbeats = alerting.report.iter().map(async |report| {
            let every = report.policy.every.into();
            repeated(turns.during(Turn::Judging, || ticks(every)), async |_| self.ping(report, client, started).await).await;
        });
        tokio::join!(renewals, evaluations, routes, join_all(deliveries), join_all(objectives), join_all(heartbeats));
        Ok(())
    }

    async fn judge(&self, metrics: &[MetricRule], started: Timestamp) -> Result<(), DeploymentError> {
        let Self { alerting, receivers, .. } = self;
        let measured = self.measure(metrics, started).await;
        let unaccepted = self.alerts.unaccepted(receivers, alerting.accept_within, Timestamp::now()).await.map_err(DeploymentError::from);
        let unheard = unaccepted.map(|alerts| {
            alerts.iter().for_each(|Occurrence { id, alert, .. }| tracing::warn!(occurrence = %id, rule = %alert.rule, "no receiver accepted this alert"));
            !alerts.is_empty()
        });
        let is_healthy = both(measured, unheard).map(|(is_healthy, is_unheard)| is_healthy && !is_unheard);
        let has_receivers = receivers.len() == alerting.receivers.declaration.len();
        let reported = self.report(EVALUATION.to_owned(), Timestamp::now(), has_receivers && matches!(is_healthy, Ok(true))).await;
        both(is_healthy, reported).map(drop)
    }

    async fn measure(&self, metrics: &[MetricRule], started: Timestamp) -> Result<bool, DeploymentError> {
        let Self { alerts: store, observations, receivers, .. } = self;
        let (through, own): (_, &str) = (Timestamp::now(), self.settings.host.as_ref());
        let Some(contact) = self.contact(through).await? else { return Ok(true) };

        let definition = self.definition("metrics");
        let (measured, failures) = store.evaluate_metrics(&definition, metrics, observations, through).await?;
        let coverage = Coverage::Except(contact.subjects().flat_map(|subject| contact.unread(subject)).chain(failures.iter().map(|_| BTreeMap::new())).collect());
        let is_judged = |alert: &Alert<_>| contact.measurements.include(&alert.subject) && !(is_absence(alert) && coverage.is_unread(&alert.subject));
        let alerts = measured.alerts.into_iter().filter(is_judged).collect();
        store.observe(&definition, &Evaluation { alerts, coverage, ..measured }, through, receivers).await?;

        let silences = [DefaultAlert::MachineSilent, DefaultAlert::CollectionLate];
        let others = contact.subjects().filter(|subject| subject.source == Source::Host && subject.name != own);
        let alerts = others.cartesian_product(silences).map(|(subject, rule)| {
            let (latest, last_off) = (contact.latest(subject), contact.machines.last_off(subject.name));
            let is_concerned = !contact.machines.is_off(subject.name, latest) && contact.machines.silence(subject.name) == rule;
            let state = if is_concerned { contact.silence(latest, last_off.map_or(started, |at| at.max(started))) } else { AlertState::Clear };
            let evidence = Silence { latest, period: contact.period, recovery: contact.machines.waiting.get(subject.name) };
            Alert { since: latest.max(last_off), ..raised(rule, [(HOST_NAME, subject.name.to_owned())], state, evidence) }
        });
        let evaluation = evaluation(&self.alerting.defaults, silences, alerts, Coverage::default());
        store.observe(&self.definition("machines"), &evaluation, through, receivers).await?;

        let excused = self.excused(contact.absent(own));
        let is_read = contact.subjects().all(|subject| subject.source == Source::Host && excused.contains(subject.name) || contact.unread(subject).is_empty());
        let is_healthy = is_read && failures.is_empty();
        DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
        Ok(is_healthy)
    }

    async fn contact(&self, through: Timestamp) -> Result<Option<Contact<'settings>>, DeploymentError> {
        let Some(measurements) = &self.alerting.measurements else { return Ok(None) };
        let period = self.settings.period;
        let query = Query {
            origin: self.origin(),
            since: Some(before(through, period, FRESH_PERIODS + SILENT_PERIODS)),
            until: Some(through),
            ..Query::from(SeriesFilter { metric: Some("collection.success".to_owned()), ..SeriesFilter::default() })
        };
        let attempts = self.observations.read(&query, through).await?.records;
        let machines = Machines::read(&self.settings.database, before(through, period, FRESH_PERIODS)).await?;
        Ok(Some(Contact { measurements, attempts, machines, period, through }))
    }

    pub(super) async fn absent(&self, through: Timestamp) -> Result<BTreeMap<String, Option<DefaultAlert>>, DeploymentError> {
        Ok(self.contact(through).await?.map_or_default(|contact| contact.absent(self.settings.host.as_ref())))
    }

    pub(super) fn excused(&self, absent: BTreeMap<String, Option<DefaultAlert>>) -> BTreeSet<String> {
        let is_reported = |alert: &Option<DefaultAlert>| alert.is_none_or(|alert| self.alerting.defaults.contains(&alert));
        absent.into_iter().filter(|(_, alert)| is_reported(alert)).map(|(host, _)| host).collect()
    }

    async fn routes(&self, run: &Run) -> Result<(), DeploymentError> {
        if self.alerting.routes.is_empty() {
            return Ok(());
        }
        let through = Timestamp::now();
        let checked = each(&self.alerting.routes, run.parallel, async |Route { endpoint, target, question }| {
            let asked = match question {
                Question::Page => Target::Http(HttpRequest { answer_limit: 0, expected: StatusCode::OK..=StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS, ..HttpRequest::from(endpoint.clone()) }),
                Question::Health { service } => Target::Grpc { endpoint: endpoint.clone(), service: service.clone() },
            };
            let check = Probe::new(self.probe_identity(endpoint.as_str()), asked, &[], self.settings.period)?.timeout(NOTIFY_TIMEOUT).check().await;
            let subject = || [("endpoint", endpoint.to_string()), ("target", target.to_string())];
            let expiry = check.certificate.map_or(AlertState::Undetermined, |validity| (validity.left(check.started) < CERTIFICATE_REMAINING).into());
            let expiring = (endpoint.scheme() == "https").then(|| raised(DefaultAlert::CertificateExpiring, subject(), expiry, check.clone()));
            let unreachable = raised(DefaultAlert::RouteUnreachable, subject(), check.failure.is_some().into(), check);
            Ok::<_, DeploymentError>(iter::once(unreachable).chain(expiring).collect::<Vec<_>>())
        });
        let (alerts, failures): (Vec<_>, Vec<_>) = checked.await.into_iter().partition_result();
        let judged = iter::once(DefaultAlert::RouteUnreachable).chain(self.alerting.measurements.is_none().then_some(DefaultAlert::CertificateExpiring));
        let coverage = Coverage::Except(failures.iter().map(|_| BTreeMap::new()).collect());
        let evaluation = evaluation(&self.alerting.defaults, judged, alerts.concat(), coverage);
        let probed = both(self.conclude(ROUTES, &evaluation, through).await, DeploymentError::all(failures));
        let reported = self.report(ROUTES.to_owned(), Timestamp::now(), probed.is_ok()).await;
        both(probed, reported).map(drop)
    }
}

impl Measurements {
    fn include(&self, subject: &BTreeMap<String, String>) -> bool {
        subject.get(HOST_NAME).is_none_or(|host| self.hosts.contains(host)) && subject.get(TARGET).is_none_or(|target| self.scrapes.contains(target))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn repeated<Event>(events: impl Stream<Item = Event>, mut work: impl AsyncFnMut(Event) -> Result<(), DeploymentError>) {
    let mut events = pin!(events);
    while let Some(event) = events.next().await {
        if let Err(error) = work(event).await {
            tracing::warn!(error = %error, "monitoring evaluation failed");
        }
    }
}

const fn is_absence(alert: &Alert<ThresholdState>) -> bool { matches!(alert.evidence.threshold, Threshold::Absent { .. }) }
