use core::fmt::{self, Display, Formatter};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use futures::StreamExt;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_monitoring::alerts::{Alert, Coverage, Evaluation, History, Occurrence, Receiver, Silence};
use zirbana_monitoring::objectives::ObjectiveReport;
use zirbana_monitoring::probes::{Check, ProbeIdentity};
use zirbana_monitoring::thresholds::ThresholdState;
use zirbana_monitoring::{MonitoringStore, Probe, ServiceLevelObjective};
use zirbana_telemetry::TelemetryStore;

use super::monitoring::{Request, metric, receiver};
use crate::accounts::Secrets;
use crate::changes::observation::Field;
use crate::errors::failure::report;
use crate::host::Run;
use crate::host::progress::Progress;
use crate::operator::Operator;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MONITORS]

#[report]
pub struct AlertListReport {
    pub machines: BTreeMap<Name, History>,
}

impl Display for AlertListReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(machine, History { alerts, silences })| {
            alerts.iter().try_for_each(|occurrence| {
                writeln!(out, "{machine}  {occurrence}")?;
                match Vec::<Field>::deserialize(&occurrence.evidence) {
                    Ok(fields) => fields.iter().try_for_each(|field| writeln!(out, "  {field}")),
                    Err(_) => writeln!(out, "  {}", occurrence.evidence),
                }
            })?;
            silences.iter().try_for_each(|silence| writeln!(out, "{machine}  {silence}"))
        })
    }
}

#[report(derive_more::Display)]
#[display("{}", machines.iter().format_with("", |(machine, silence), out| out(&format_args!("{machine}  {silence}\n"))))]
pub struct AlertSilenceReport {
    pub machines: BTreeMap<Name, Silence>,
}

#[report(derive_more::Display)]
#[display("{machine}  {}  acknowledged\n", alert.id)]
pub struct AlertAcknowledgeReport {
    pub machine: Name,
    pub alert: Occurrence,
}

// --- [EVALUATION]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(transparent)]
pub struct ThresholdReport(pub Vec<Alert<ThresholdState>>);

impl Display for ThresholdReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|Alert { rule, subject, state, evidence, .. }| {
            write!(out, "{rule} · {} · {state}", subject.iter().format_with(" ", |(name, value), shown| shown(&format_args!("{name}={value}"))))?;
            evidence.latest.iter().try_for_each(|(at, value)| write!(out, " · {value} at {at}"))?;
            writeln!(out)
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [MONITORS]

impl Operator<'_> {
    pub async fn alerts(&self, machine: Option<&Name>, active: bool, since: Option<Timestamp>, limit: NonZero<u32>) -> Result<(AlertListReport, Vec<DeploymentError>), DeploymentError> {
        let (machines, unread) = self.monitors(&self.state().await?).ask_all(machine, Request::List { active, since, limit }).await?;
        Ok((AlertListReport { machines }, unread))
    }

    pub async fn silence_alerts(&self, machine: Option<&Name>, silence: Silence) -> Result<(AlertSilenceReport, Vec<DeploymentError>), DeploymentError> {
        let (machines, unread) = self.monitors(&self.state().await?).ask_all(machine, Request::Silence(silence)).await?;
        Ok((AlertSilenceReport { machines }, unread))
    }

    pub async fn acknowledge_alert(&self, machine: Option<&Name>, occurrence: Uuid) -> Result<AlertAcknowledgeReport, DeploymentError> {
        let (answers, unread) = self.monitors(&self.state().await?).ask_all::<Option<Occurrence>>(machine, Request::Acknowledge { occurrence }).await?;
        answers.into_iter().find_map(|(machine, alert)| Some(AlertAcknowledgeReport { machine, alert: alert? })).ok_or_else(|| {
            let unknown = || DeploymentError::refused(occurrence, "no firing alert has this occurrence ID");
            DeploymentError::all(unread).err().unwrap_or_else(unknown)
        })
    }
}

// --- [EVALUATION]

impl Operator<'_> {
    pub async fn judge_alerts(
        &self,
        history: &Path,
        until: Option<Timestamp>,
        ended: BTreeMap<String, String>,
        receiver: Option<Receiver>,
        timeout: Duration,
    ) -> Result<(ThresholdReport, Vec<DeploymentError>), DeploymentError> {
        let (telemetry, monitoring, through) = (TelemetryStore::new(history), MonitoringStore::new(history), until.unwrap_or_else(Timestamp::now));
        let definition = format!("{}/{}/manual/metrics", self.document.backend, self.name());
        let ending = (until.is_none() && !ended.is_empty()).then(|| Evaluation::<()> { definition: definition.clone(), through, coverage: Coverage::Only(ended), .. });
        let judging = async || {
            OptionFuture::from(ending.as_ref().map(|ending| monitoring.observe(ending, &[]))).await.transpose()?;
            let origin = self.origin();
            let metrics = self.environment.alerts.iter().map(|alert| metric(alert, &origin)).collect::<Vec<_>>();
            let (evaluation, unread) = monitoring.evaluate_metrics(&definition, &metrics, &telemetry, BTreeSet::new(), through).await?;
            DeploymentError::all(unread.into_iter().map(DeploymentError::from))?;
            Ok::<_, DeploymentError>(evaluation)
        };
        let evaluation = self.run.bounded(judging).await?;
        let telling = async || {
            let (receivers, refused) = match receiver {
                Some(receiver) => (vec![receiver], Vec::new()),
                None => self.alert_receivers(timeout).await,
            };
            let told = self.run.tell(&monitoring, &evaluation, &receivers).await;
            DeploymentError::all(refused.into_iter().chain(told.err()))
        };
        let told = if until.is_none() { self.run.bounded(telling).await } else { Ok(()) };
        Ok((ThresholdReport(evaluation.alerts), told.err().into_iter().collect()))
    }

    async fn alert_receivers(&self, timeout: Duration) -> (Vec<Receiver>, Vec<DeploymentError>) {
        let needs_secrets = self.environment.alert_receivers().any(|receiver| receiver.variables().next().is_some());
        let (secrets, unread) = match Secrets::application_if(self, self.run, self.host, needs_secrets).await {
            Ok(secrets) => (secrets, None),
            Err(source) => (Secrets::default(), Some(source)),
        };
        let (receivers, refused): (Vec<_>, Vec<_>) = self.environment.alert_receivers().map(|declared| receiver(declared, &secrets.names, timeout)).partition_result();
        (receivers, unread.into_iter().chain(refused).collect())
    }
}

impl Run {
    pub(crate) async fn tell<Evidence: Serialize>(&self, store: &MonitoringStore, evaluation: &Evaluation<Evidence>, receivers: &[Receiver]) -> Result<(), DeploymentError> {
        store.observe(evaluation, receivers).await?;
        let delivering = receivers.iter().map(async |receiver| {
            let report = store.deliver_to(&evaluation.definition, receiver, Timestamp::now()).await?;
            report.resent.into_iter().for_each(|resend| self.progressed(Progress::Resend(resend)));
            DeploymentError::all(report.failures.into_iter().map(|failure| DeploymentError::reported(failure.source.kind().into(), failure)))
        });
        DeploymentError::settled(delivering).await
    }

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
            let report = store.evaluate(probe, objective, until.unwrap_or_else(Timestamp::now)).await?;
            let sent = reply(&report);
            let telling = receiver.filter(|_| until.is_none()).map(async |receiver| self.tell(store, &report.evaluation(), &[receiver]).await);
            DeploymentError::all(sent.err().into_iter().chain(OptionFuture::from(telling).await.and_then(Result::err)))
        };
        self.bounded(judging).await
    }
}
