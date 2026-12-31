use core::pin::pin;

use futures::StreamExt;
use futures::future::OptionFuture;
use jiff::Timestamp;
use zirbana_monitoring::alerts::Receiver;
use zirbana_monitoring::objectives::ObjectiveReport;
use zirbana_monitoring::probes::{Check, ProbeIdentity};
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};

use crate::DeploymentError;
use crate::errors::class::FailureClass;
use crate::host::Run;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Run {
    pub(crate) async fn probe(&self, store: &MonitoringStore, probe: Probe<'_>, watch: bool, reply: &mut dyn FnMut(&Check<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let mut record = async |check: Check<'_>| {
            let sent = reply(&check);
            store.record_checks(check.probe, [&check]).await?;
            sent.map(|()| check.failure.is_none())
        };
        if watch {
            let watching = async || {
                let mut checks = pin!(probe.checks());
                while let Some(check) = checks.next().await {
                    record(check).await?;
                }
                Ok::<_, DeploymentError>(())
            };
            self.serve(watching).await
        } else {
            let unanswered = || DeploymentError::reported(FailureClass::Unavailable, "the endpoint did not answer as the probe expects");
            self.bounded(async || record(probe.check().await).await?.ok_or_else(unanswered)).await
        }
    }

    pub(crate) async fn judge_objective(
        &self,
        store: &MonitoringStore,
        probe: ProbeIdentity<'_>,
        objective: &ServiceLevelObjective,
        until: Option<Timestamp>,
        receiver: Option<Receiver>,
        reply: &mut dyn FnMut(&ObjectiveReport<'_>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let judging = async || {
            let now = Timestamp::now();
            let report = store.evaluate(probe, objective, until.unwrap_or(now), now).await?;
            let sent = reply(&report);
            let telling = receiver.map(async |receiver| self.tell(store, &report.definition(), &report.evaluation(), report.through, &[receiver]).await);
            DeploymentError::all(sent.err().into_iter().chain(OptionFuture::from(telling).await.and_then(Result::err)))
        };
        self.bounded(judging).await
    }
}
