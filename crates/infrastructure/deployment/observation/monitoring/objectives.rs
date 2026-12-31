use core::{ops::Range, time::Duration};

use futures::stream::StreamExt;
use jiff::{SignedDuration, Timestamp};
use zirbana::monitoring::{Indicator, Objective};
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_monitoring::alerts::Rule;
use zirbana_monitoring::objectives::BurnRate;
use zirbana_monitoring::probes::{Check, CheckResult, ProbeIdentity, Target};
use zirbana_monitoring::{InvalidSetting, Probe, ServiceLevelObjective};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::storage::{Query, ReleaseFilter};

use super::evaluation::repeated;
use super::roles::Turn;
use super::turns::Turns;
use super::{Monitor, heartbeat};
use crate::DeploymentError;
use crate::errors::both;
use crate::observation::{FRESH_PERIODS, before, ticks};

// --- [TYPES] ---------------------------------------------------------------------------

enum Source<'settings> {
    Probe { probe: Probe<'settings>, is_pinned: bool },
    Requests { origin: ServiceIdentity, target: String, within: Option<Duration> },
}

pub(super) struct Watched<'settings> {
    source: Source<'settings>,
    category: String,
    worker: String,
    identity: ProbeIdentity<'settings>,
    objective: ServiceLevelObjective,
}

impl Watched<'_> {
    pub(super) async fn watch(self, monitor: &Monitor<'_>, turns: &Turns) {
        match &self.source {
            Source::Probe { probe, is_pinned } => {
                let judge = async |check: Check<'_>| self.judge(monitor, Ok(vec![CheckResult::from(&check)]), Duration::ZERO).await;
                if *is_pinned { repeated(probe.clone().checks(), judge).await } else { repeated(turns.during(Turn::Probing, || probe.clone().checks()), judge).await }
            }
            Source::Requests { origin, target, within } => {
                let (period, mut recorded) = (monitor.settings.period, None);
                repeated(turns.during(Turn::Judging, || ticks(period).enumerate()), async |(look, _)| {
                    let unsettled = self.unsettled(monitor, recorded.take().filter(|_| look > 0)).await?;
                    let end = unsettled.end;
                    let query = Query::from(ReleaseFilter { target: Some(target.clone()), step: SignedDuration::try_from(period).ok(), ..ReleaseFilter::default() });
                    let counted = monitor.counted(Query { origin: origin.clone(), ..query }, unsettled, *within).await;
                    self.judge(monitor, counted, period).await?;
                    recorded = Some(end);
                    Ok(())
                })
                .await;
            }
        }
    }

    async fn unsettled(&self, monitor: &Monitor<'_>, recorded: Option<Timestamp>) -> Result<Range<Timestamp>, DeploymentError> {
        let Range { start, end } = self.objective.range(Timestamp::now());
        let recorded = match recorded {
            Some(recorded) => recorded,
            None => monitor.alerts.results(self.identity, start..end).await?.last().map_or(start, |latest| latest.started),
        };
        let open = before(end, monitor.settings.period, FRESH_PERIODS);
        Ok(self.objective.range(recorded.min(open).max(start)).end..end)
    }

    async fn judge(&self, monitor: &Monitor<'_>, results: Result<Vec<CheckResult>, DeploymentError>, open: Duration) -> Result<(), DeploymentError> {
        let evaluated = async {
            monitor.alerts.record_checks(self.identity, results?).await?;
            let now = Timestamp::now();
            let report = monitor.alerts.evaluate(self.identity, &self.objective, now.saturating_sub(open).unwrap_or(Timestamp::MIN), now).await?;
            monitor.conclude(&self.category, &report.evaluation(), now).await
        }
        .await;
        let reported = monitor.report(self.worker.clone(), Timestamp::now(), evaluated.is_ok()).await;
        both(evaluated, reported).map(drop).map_err(|error| error.during(format!("evaluate {}", self.category)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn objective(declared: &Objective, period: Duration) -> Result<ServiceLevelObjective, InvalidSetting> {
    let interval = match declared.of {
        Indicator::Probe { every, .. } => every.into(),
        Indicator::Requests { .. } => period,
    };
    let rules = declared.alerts.iter().map(|alert| Rule {
        name: alert.name.to_string(),
        severity: alert.severity,
        condition: BurnRate { budget: alert.budget, short: alert.short.into(), long: alert.long.into() },
    });
    ServiceLevelObjective::new(declared.name.to_string(), declared.target, declared.window.into(), interval, rules)
}

impl<'settings> Monitor<'settings> {
    pub(super) fn objectives(&self) -> Result<Vec<Watched<'settings>>, InvalidSetting> {
        let watched = self.alerting.objectives.iter().map(|declared| {
            let identity = self.probe_identity(declared.name.as_ref());
            let source = match &declared.of {
                Indicator::Probe { endpoint, every, timeout, on } => {
                    let probe = Probe::new(identity, Target::try_from(endpoint.clone())?, &[], (*every).into())?;
                    Source::Probe { probe: probe.timeout(timeout.unwrap_or(*every).into()), is_pinned: on.is_some() }
                }
                Indicator::Requests { to, within } => Source::Requests { origin: self.program(to), target: to.to_string(), within: within.map(Into::into) },
            };
            Ok(Watched { source, category: format!("objectives/{}", declared.name), worker: heartbeat::worker(&declared.name), identity, objective: objective(declared, self.settings.period)? })
        });
        watched.collect()
    }

    fn program(&self, address: &Address) -> ServiceIdentity {
        let container = || Id::<{ Kind::Container }>::try_from(address).ok().map(|id| id.name().to_string());
        let (name, process) = match ProcessReference::try_from(address) {
            Ok(ProcessReference { app, process }) => (Some(app.name().to_string()), Some(process.to_string())),
            Err(_) => (container(), None),
        };
        ServiceIdentity { name, process, ..self.origin() }
    }

    async fn counted(&self, query: Query<ReleaseFilter>, Range { start, end }: Range<Timestamp>, within: Option<Duration>) -> Result<Vec<CheckResult>, DeploymentError> {
        let now = Timestamp::now();
        let read = self.observations.read(&Query { since: Some(before(start, self.settings.period, 1)), until: Some(now), ..query }, now).await?.records;
        let periods = read.iter().flat_map(|counted| counted.periods.range(start..end));
        Ok(periods.filter_map(|(since, period)| CheckResult::requests(*since, &period.traffic, within)).collect())
    }
}
