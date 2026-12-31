use core::{ops::Range, time::Duration};

use futures::FutureExt;
use futures::future::LocalBoxFuture;
use futures::stream::StreamExt;
use jiff::{SignedDuration, Timestamp};
use zirbana::monitoring::{Indicator, Objective};
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_monitoring::alerts::Rule;
use zirbana_monitoring::objectives::BurnRate;
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity, Target};
use zirbana_monitoring::{InvalidSetting, Probe, ServiceLevelObjective};
use zirbana_telemetry::ServiceIdentity;
use zirbana_telemetry::storage::{Query, ReleaseFilter};

use super::Evaluator;
use super::evaluation::repeated;
use super::roles::Work;
use super::turns::Turns;
use crate::errors::both;
use crate::observation::{before, freshness, ticks};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

struct Watched<'run> {
    evaluator: &'run Evaluator<'run>,
    work: &'run Work,
    identity: ProbeIdentity<'run>,
    objective: ServiceLevelObjective,
}

impl Watched<'_> {
    async fn unsettled(&self, recorded: Option<Timestamp>) -> Result<Range<Timestamp>, DeploymentError> {
        let Range { start, end } = self.objective.range(Timestamp::now());
        let recorded = match recorded {
            Some(recorded) => recorded,
            None => self.evaluator.alerts.results(self.identity, start..end).await?.last().map_or(start, |latest| latest.started),
        };
        let open = before(end, freshness(self.evaluator.settings.period), 1);
        Ok(self.objective.range(recorded.min(open).max(start)).end..end)
    }

    async fn judge(&self, results: Result<Vec<CheckResult>, DeploymentError>, open: Duration) -> Result<(), DeploymentError> {
        let Self { evaluator, work: Work { task, .. }, identity, objective } = self;
        let evaluated = async {
            evaluator.alerts.record_checks(*identity, results?).await?;
            let now = Timestamp::now();
            let report = evaluator.alerts.evaluate(*identity, objective, before(now, open, 1), now).await?;
            evaluator.conclude(task, &report.evaluation(), now).await
        }
        .await;
        let reported = evaluator.report(task, Timestamp::now(), evaluated.is_ok()).await;
        both(evaluated, reported).map(drop).map_err(during(format_args!("evaluate {task}")))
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

impl<'settings> Evaluator<'settings> {
    pub(super) fn follow<'run>(&'run self, work: &'settings Work, declared: &'settings Objective, turns: &'run Turns) -> Result<LocalBoxFuture<'run, ()>, InvalidSetting> {
        let (period, identity) = (self.settings.period, self.probe_identity(declared.name.as_ref()));
        let watched = Watched { evaluator: self, work, identity, objective: objective(declared, period)? };
        Ok(match &declared.of {
            Indicator::Probe { endpoint, every, timeout, .. } => {
                let probe = Probe::new(identity, Target::try_from(endpoint.clone())?, &[], (*every).into())?.timeout(timeout.unwrap_or(*every).into());
                let judging = async move {
                    repeated(turns.during(work, || probe.clone().checks()), async |check| watched.judge(Ok(vec![CheckResult::from(&check)]), Duration::ZERO).await).await;
                };
                judging.boxed_local()
            }
            Indicator::Requests { to, within } => {
                let filter = ReleaseFilter { target: Some(to.to_string()), step: SignedDuration::try_from(period).ok(), ..ReleaseFilter::default() };
                let (query, within) = (Query { origin: self.program(to), ..Query::from(filter) }, within.map(Into::into));
                let judging = async move {
                    let mut recorded = None;
                    repeated(turns.during(work, || ticks(period).enumerate()), async |(look, _)| {
                        let unsettled = watched.unsettled(recorded.take().filter(|_| look > 0)).await?;
                        let end = unsettled.end;
                        watched.judge(self.counted(query.clone(), unsettled, within).await, period).await?;
                        recorded = Some(end);
                        Ok(())
                    })
                    .await;
                };
                judging.boxed_local()
            }
        })
    }

    fn program(&self, address: &Address) -> ServiceIdentity {
        let container = || Id::<{ Kind::Container }>::try_from(address).ok().map(|id| id.name().to_string());
        let (name, process) = match ProcessReference::try_from(address) {
            Ok(ProcessReference { app, process }) => (Some(app.name().to_string()), Some(process.to_string())),
            Err(_) => (container(), None),
        };
        ServiceIdentity { name, process, ..self.settings.origin() }
    }

    async fn counted(&self, query: Query<ReleaseFilter>, Range { start, end }: Range<Timestamp>, within: Option<Duration>) -> Result<Vec<CheckResult>, DeploymentError> {
        let now = Timestamp::now();
        let read = self.observations.read(&Query { since: Some(before(start, self.settings.period, 1)), until: Some(now), ..query }, now).await?.records;
        let periods = read.iter().flat_map(|counted| counted.periods.range(start..end));
        Ok(periods.filter_map(|(since, period)| CheckResult::requests(*since, &period.traffic, within)).collect())
    }
}
