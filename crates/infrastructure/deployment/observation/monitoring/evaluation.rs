use core::{fmt::Display, iter, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::FutureExt;
use futures::future::{LocalBoxFuture, join, join_all};
use futures::stream::{Stream, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use opentelemetry_semantic_conventions::attribute::{HOST_NAME, SYSTEM_FILESYSTEM_MODE};
use opentelemetry_semantic_conventions::metric::SYSTEM_FILESYSTEM_UTILIZATION;
use reqwest::{Client, redirect::Policy};
use serde::Serialize;
use tokio::time::Instant;
use zirbana::monitoring::DefaultAlert;
use zirbana::names::Name;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, Evaluation, Occurrence, Rule};
use zirbana_monitoring::probes::{ProbeIdentity, Target};
use zirbana_monitoring::storage::RetentionSubject;
use zirbana_monitoring::thresholds::{Limit, MetricRule, Reading, Side, Threshold, ThresholdState};
use zirbana_monitoring::{InvalidSetting, Probe};
use zirbana_provisioning::record::Waiting;
use zirbana_telemetry::storage::{Query, SeriesFilter, StoredSeries};

use super::heartbeat::{self, Leader};
use super::roles::{Measurements, Task, Work};
use super::turns::{RENEWAL, Turns};
use super::{DEFAULT_RETENTION, Evaluator, NOTIFY_TIMEOUT, Route, evaluation, raised};
use crate::errors::both;
use crate::host::{Run, each};
use crate::observation::{Source, before, freshness, ticks};
use crate::{DeploymentError, during};

// --- [VALUES] --------------------------------------------------------------------------

const CERTIFICATE_REMAINING: f64 = 1.0 / 6.0;
const SILENT_PERIODS: u32 = 5;
const TARGET: &str = "collection.target";
const WATCH: &str = "monitor";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
pub(super) struct Silence {
    #[serde(skip)]
    pub(super) rule: DefaultAlert,
    #[serde(skip)]
    pub(super) since: Option<Timestamp>,
    pub(super) latest: Option<Timestamp>,
    pub(super) period: Duration,
    pub(super) recovery: Option<Waiting>,
}

pub(super) struct Absence<'monitor> {
    pub(super) machine: &'monitor Name,
    pub(super) silence: Option<Silence>,
}

pub(super) struct Standing<'monitor> {
    gaps: BTreeSet<BTreeMap<String, String>>,
    absence: Option<Absence<'monitor>>,
}

impl<'monitor> Standing<'monitor> {
    pub(super) fn absentee(&self, has_waited: bool) -> Option<&'monitor Name> { self.absence.as_ref().filter(|absence| has_waited || absence.silence.is_none()).map(|absence| absence.machine) }

    pub(super) fn excused(&self, reported: &BTreeSet<DefaultAlert>) -> Option<&'monitor Name> {
        let excuses = |absence: &&Absence<'_>| absence.silence.as_ref().is_none_or(|silence| reported.contains(&silence.rule));
        self.absence.as_ref().filter(excuses).map(|absence| absence.machine)
    }
}

impl<'settings> Evaluator<'settings> {
    // --- [RULES]

    pub(super) fn scope(&self) -> String { format!("{}/{}", self.settings.backend, self.settings.environment) }

    pub(super) fn definition(&self, category: impl Display) -> String { format!("{}/{WATCH}/{category}", self.scope()) }

    pub(super) fn probe_identity(&self, name: &'settings str) -> ProbeIdentity<'settings> {
        ProbeIdentity { namespace: self.settings.backend.as_ref(), environment: self.settings.environment.as_ref(), name, location: self.settings.host.as_ref() }
    }

    fn metrics(&self) -> Result<Vec<MetricRule>, InvalidSetting> {
        let (period, origin) = (self.settings.period, self.settings.origin());
        let (fresh_for, window, instant) = (freshness(period), period.saturating_mul(SILENT_PERIODS), Duration::ZERO);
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

    pub(super) async fn conclude<Evidence: Serialize>(&self, category: impl Display, evaluation: &Evaluation<Evidence>, through: Timestamp) -> Result<(), DeploymentError> {
        let definition = self.definition(category);
        let concluding =
            if self.settings.judges() { self.alerts.observe(&definition, evaluation, through, &self.receivers).await } else { self.alerts.forward(&definition, evaluation, through).await };
        Ok(concluding?)
    }

    pub(super) async fn watch(&self, run: &Run, turns: &Turns) -> Result<(), DeploymentError> {
        let Self { settings, alerting, alerts, receivers, .. } = self;
        let (started, scope) = (Timestamp::now(), &self.scope());
        let window = self.objectives().map(|declared| Duration::from(declared.window)).fold(DEFAULT_RETENTION, Duration::max);
        alerts.retain([(RetentionSubject::Alerts, alerting.retain), (RetentionSubject::Checks, window)], started).await?;
        alerts.retain_definitions(&format!("{scope}/{WATCH}"), &alerting.works.iter().map(|work| self.definition(&work.task)).collect(), started).await?;
        let client = &Client::builder().timeout(NOTIFY_TIMEOUT).redirect(Policy::none()).build().map_err(heartbeat::unreachable)?;
        let works = alerting.works.iter().filter(|work| work.performers.contains(&settings.host));
        let works = works.map(|work| self.perform(work, run, turns, client, started)).collect::<Result<Vec<_>, _>>()?;
        self.renew(turns, client, Instant::now()).await?;

        let renewals = repeated(ticks(RENEWAL), async |at| self.renew(turns, client, at).await);
        let deliveries = receivers.iter().map(|receiver| {
            repeated(alerts.deliver_when_due(scope, receiver), async |report| {
                let report = report.map_err(during(format_args!("deliver alerts to {}", receiver.name())))?;
                report.resent.iter().for_each(|resend| tracing::warn!("{resend}"));
                report.failures.iter().for_each(|failure| tracing::warn!(error = %failure, "alert delivery failed"));
                Ok(())
            })
        });
        tokio::join!(renewals, join_all(works), join_all(deliveries));
        Ok(())
    }

    fn perform<'run>(&'run self, work: &'settings Work, run: &'run Run, turns: &'run Turns, client: &'run Client, started: Timestamp) -> Result<LocalBoxFuture<'run, ()>, InvalidSetting> {
        let period = self.settings.period;
        Ok(match &work.task {
            Task::Evaluation(measurements) => {
                let rules = self.metrics()?;
                let evaluating = async move {
                    let judging = repeated(turns.during(work, || ticks(period)), async |_| self.judge(work, measurements, &rules, started).await);
                    let pinging = self.alerting.heartbeat.iter().map(async |heartbeat| {
                        repeated(turns.during(work, || ticks(heartbeat.every.into())), async |_| self.ping(heartbeat, client, started).await).await;
                    });
                    join(judging, join_all(pinging)).await;
                };
                evaluating.boxed_local()
            }
            Task::Routes(routes) => async move { repeated(turns.during(work, || ticks(period)), async |_| self.routes(work, routes, run).await).await }.boxed_local(),
            Task::Objective(declared) => self.follow(work, declared, turns)?,
        })
    }

    // --- [MEASUREMENTS]

    async fn judge(&self, work: &Work, measurements: &Measurements, rules: &[MetricRule], started: Timestamp) -> Result<(), DeploymentError> {
        const ACCEPTANCE_TIME: Duration = Duration::from_mins(5);
        let Self { alerting, receivers, .. } = self;
        let measured = self.measure(work, measurements, rules, started).await;
        let accept_within = alerting.heartbeat.as_ref().map_or(ACCEPTANCE_TIME, |heartbeat| heartbeat.every.into());
        let unaccepted = self.alerts.unaccepted(receivers, accept_within, Timestamp::now()).await.map_err(DeploymentError::from);
        let unheard = unaccepted.map(|alerts| {
            alerts.iter().for_each(|Occurrence { id, alert, .. }| tracing::warn!(occurrence = %id, rule = %alert.rule, "no receiver accepted this alert"));
            !alerts.is_empty()
        });
        let is_healthy = both(measured, unheard).map(|(is_healthy, is_unheard)| is_healthy && !is_unheard);
        let has_receivers = receivers.len() == alerting.receivers.declaration.len();
        let reported = self.report(&work.task, Timestamp::now(), has_receivers && matches!(is_healthy, Ok(true))).await;
        both(is_healthy, reported).map(drop)
    }

    async fn measure(&self, work: &Work, Measurements { hosts, scrapes }: &Measurements, rules: &[MetricRule], started: Timestamp) -> Result<bool, DeploymentError> {
        let Self { settings, alerting, alerts: store, observations, receivers } = self;
        let through = Timestamp::now();
        let standings = self.standings(through).await?;

        let definition = self.definition(format_args!("{}/metrics", work.task));
        let (measured, failures) = store.evaluate_metrics(&definition, rules, observations, through).await?;
        let gaps = standings.iter().flat_map(|standing| &standing.gaps).cloned();
        let coverage = Coverage::Except(gaps.chain(failures.iter().map(|_| BTreeMap::new())).collect());
        let is_absence = |alert: &Alert<ThresholdState>| matches!(alert.evidence.threshold, Threshold::Absent { .. });
        let is_judged = |alert: &Alert<ThresholdState>| {
            let [host, target] = [HOST_NAME, TARGET].map(|label| alert.subject.get(label));
            let is_measured = host.is_none_or(|host| hosts.contains::<str>(host)) && target.is_none_or(|target| scrapes.contains(target));
            is_measured && !(is_absence(alert) && coverage.is_unread(&alert.subject))
        };
        let alerts = measured.alerts.into_iter().filter(is_judged).collect();
        store.observe(&definition, &Evaluation { alerts, coverage, ..measured }, through, receivers).await?;

        let silent = standings.iter().filter_map(|standing| {
            let Absence { machine, silence } = standing.absence.as_ref()?;
            let silence = silence.as_ref()?;
            let is_silent = silence.since.map_or(started, |at| at.max(started)) <= before(through, settings.period, SILENT_PERIODS);
            Some(Alert { since: silence.since, ..raised(silence.rule, [(HOST_NAME, machine.to_string())], AlertState::decided(is_silent, true), silence) })
        });
        let evaluation = evaluation(&alerting.defaults, [DefaultAlert::MachineSilent, DefaultAlert::CollectionLate], silent, Coverage::default());
        store.observe(&self.definition(format_args!("{}/machines", work.task)), &evaluation, through, receivers).await?;

        DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
        Ok(standings.iter().all(|standing| standing.gaps.is_empty() || standing.excused(&alerting.defaults).is_some()))
    }

    pub(super) async fn standings(&self, through: Timestamp) -> Result<Vec<Standing<'settings>>, DeploymentError> {
        let Some((_, Measurements { hosts, scrapes })) = self.measured() else { return Ok(Vec::new()) };
        let (settings, period) = (self.settings, self.settings.period);
        let fresh = before(through, freshness(period), 1);
        let query = Query {
            origin: settings.origin(),
            since: Some(before(fresh, period, SILENT_PERIODS)),
            until: Some(through),
            ..Query::from(SeriesFilter { metric: Some("collection.success".to_owned()), ..SeriesFilter::default() })
        };
        let attempts = self.observations.read(&query, through).await?.records;
        let leader = Leader::read(&settings.database).await?.since(fresh);
        let standing = |source: Source, label: &str, name: &str, other: Option<&'settings Name>| {
            let own = || BTreeMap::from([(label.to_owned(), name.to_owned())]);
            let of_series = |series: &StoredSeries| series.subject().into_iter().filter(|(label, _)| label != Source::LABEL && !label.starts_with("metric")).collect();
            let readings = attempts.iter().filter(|series| series.has(label, name)).filter_map(|series| Some((series, series.samples.last()?))).collect_vec();
            let latest = readings.iter().filter(|(series, _)| series.has(Source::LABEL, source.into())).map(|(_, sample)| sample.at).max();
            let gaps = latest.filter(|at| *at >= fresh).map_or_else(
                || BTreeSet::from([own()]),
                |attempted| {
                    let failed = readings.iter().filter(|(_, sample)| sample.at >= attempted && sample.value != Some(1.0));
                    failed.map(|(series, _)| if source == Source::Host { of_series(series) } else { own() }).collect()
                },
            );
            Standing { gaps, absence: other.and_then(|machine| leader.absence(machine, latest, fresh, period)) }
        };
        let hosts = hosts.iter().map(|machine| standing(Source::Host, HOST_NAME, machine.as_ref(), Some(machine).filter(|machine| **machine != settings.host)));
        Ok(hosts.chain(scrapes.iter().map(|target| standing(Source::Prometheus, TARGET, target, None))).collect())
    }

    // --- [ROUTES]

    async fn routes(&self, work: &Work, routes: &[Route], run: &Run) -> Result<(), DeploymentError> {
        let through = Timestamp::now();
        let checked = each(routes, run.parallel, async |Route { endpoint, target }| {
            let asked = Target::try_from(endpoint.clone())?.with_any_answer();
            let check = Probe::new(self.probe_identity(endpoint.as_str()), asked, &[], self.settings.period)?.timeout(NOTIFY_TIMEOUT).check().await;
            let subject = || [("endpoint", endpoint.to_string()), ("target", target.to_string())];
            let expiry = check.certificate.map_or(AlertState::Undetermined, |validity| (validity.left(check.started) < CERTIFICATE_REMAINING).into());
            let expiring = matches!(endpoint.scheme(), "https" | "grpcs").then(|| raised(DefaultAlert::CertificateExpiring, subject(), expiry, check.clone()));
            let unreachable = raised(DefaultAlert::RouteUnreachable, subject(), check.failure.is_some().into(), check);
            Ok::<_, DeploymentError>(iter::once(unreachable).chain(expiring).collect::<Vec<_>>())
        });
        let (alerts, failures): (Vec<_>, Vec<_>) = checked.await.into_iter().partition_result();
        let judged = iter::once(DefaultAlert::RouteUnreachable).chain(self.settings.collecting.is_none().then_some(DefaultAlert::CertificateExpiring));
        let coverage = Coverage::Except(failures.iter().map(|_| BTreeMap::new()).collect());
        let evaluation = evaluation(&self.alerting.defaults, judged, alerts.concat(), coverage);
        let probed = both(self.conclude(&work.task, &evaluation, through).await, DeploymentError::all(failures));
        let reported = self.report(&work.task, Timestamp::now(), probed.is_ok()).await;
        both(probed, reported).map(drop)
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
