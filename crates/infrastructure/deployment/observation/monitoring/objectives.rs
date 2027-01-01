use core::{ops::Range, time::Duration};

use futures::FutureExt;
use futures::future::LocalBoxFuture;
use jiff::{SignedDuration, Timestamp};
use zirbana::monitoring::{Indicator, Objective};
use zirbana_monitoring::alerts::{Evaluation, Rule};
use zirbana_monitoring::objectives::BurnRate;
use zirbana_monitoring::probes::{CheckResult, ProbeIdentity, Target};
use zirbana_monitoring::{InvalidSetting, Probe, ServiceLevelObjective};
use zirbana_telemetry::storage::{Query, ReleaseFilter};

use super::Evaluator;
use super::evaluation::repeated;
use super::roles::Work;
use super::turns::Turns;
use crate::DeploymentError;
use crate::host::ownership::Component;
use crate::observation::{before, freshness, ticks, workload};

// --- [TYPES] ---------------------------------------------------------------------------

struct Watched<'run> {
    evaluator: &'run Evaluator<'run>,
    work: &'run Work,
    identity: ProbeIdentity<'run>,
    objective: ServiceLevelObjective,
}

impl Watched<'_> {
    async fn unsettled(&self, counted: Option<Timestamp>) -> Result<Range<Timestamp>, DeploymentError> {
        let Range { start, end } = self.objective.range(Timestamp::now());
        let recorded = match counted {
            Some(_) => counted,
            None => self.evaluator.alerts.latest_check(self.identity).await?,
        };
        let recorded = recorded.unwrap_or(start);
        let open = before(end, freshness(self.evaluator.settings.period()), 1);
        Ok(self.objective.range(recorded.min(open).max(start)).end..end)
    }

    async fn judge(&self, results: Result<Vec<CheckResult>, DeploymentError>, open: Duration) -> Result<(), DeploymentError> {
        let Self { evaluator, work: Work { task, .. }, identity, objective } = self;
        let judging = async {
            evaluator.alerts.record_checks(*identity, results?).await?;
            let now = Timestamp::now();
            let report = evaluator.alerts.evaluate(*identity, objective, before(now, open, 1)).await?;
            evaluator.conclude(&Evaluation { definition: evaluator.definition(task), through: now, ..report.evaluation() }).await.map(|()| true)
        };
        evaluator.reported(task, judging).await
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
        let (period, identity) = (self.settings.period(), self.probe_identity(declared.name.as_ref()));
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
                let (query, within) = (Query { origin: workload(&self.settings.origin(), Component::try_from(to).ok().as_ref(), None, None), ..Query::from(filter) }, within.map(Into::into));
                let judging = async move {
                    let mut counted = None;
                    repeated(turns.during(work, || ticks(period)), async |_| {
                        let unsettled = watched.unsettled(counted.take()).await?;
                        let end = unsettled.end;
                        watched.judge(self.counted(query.clone(), unsettled, within).await, period).await?;
                        counted = Some(end);
                        Ok(())
                    })
                    .await;
                };
                judging.boxed_local()
            }
        })
    }

    async fn counted(&self, query: Query<ReleaseFilter>, Range { start, end }: Range<Timestamp>, within: Option<Duration>) -> Result<Vec<CheckResult>, DeploymentError> {
        let now = Timestamp::now();
        let read = self.observations.read(&Query { since: Some(before(start, self.settings.period(), 1)), until: Some(now), ..query }, now).await?.records;
        let periods = read.iter().flat_map(|counted| counted.periods.range(start..end));
        Ok(periods.filter_map(|(since, period)| CheckResult::requests(*since, &period.traffic, within)).collect())
    }
}
