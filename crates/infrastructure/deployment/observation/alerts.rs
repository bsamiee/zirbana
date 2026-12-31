use core::fmt::{self, Display, Formatter};
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_monitoring::MonitoringStore;
use zirbana_monitoring::alerts::{Alert, AlertState, Coverage, Evaluation, History, Occurrence, Receiver, Recipient, Silence};
use zirbana_monitoring::thresholds::ThresholdState;
use zirbana_telemetry::TelemetryStore;

use super::monitoring::{Request, metric, receivers};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::changes::comparison::Difference;
use crate::host::Run;
use crate::host::progress::Progress;
use crate::operator::Operator;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct AlertListReport {
    pub machines: BTreeMap<Name, History>,
}

impl Display for AlertListReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(machine, History { alerts, silences })| {
            alerts.iter().try_for_each(|Occurrence { id, alert, severity, state, opened, through, acknowledged, evidence, recipients }| {
                write!(out, "{machine}  {id}  {severity}  {}  {}  opened {opened}  ", alert.definition, alert.rule)?;
                match state {
                    AlertState::Clear => write!(out, "recovered {through}"),
                    AlertState::Undetermined => out.write_str("open, latest reading undetermined"),
                    AlertState::Firing => out.write_str("firing"),
                }?;
                acknowledged.iter().try_for_each(|at| write!(out, "  acknowledged {at}"))?;
                writeln!(out, "  {}", alert.subject.iter().format_with(" ", |(key, value), output| output(&format_args!("{key}={value}"))))?;
                match Difference::deserialize(evidence) {
                    Ok(difference) => difference.fields.iter().try_for_each(|field| writeln!(out, "  {field}")),
                    Err(_) => writeln!(out, "  {evidence}"),
                }?;
                recipients.values().try_for_each(|Recipient { receiver, firing, recovery }| {
                    writeln!(out, "{machine}  {id}  {receiver}  firing  {firing}")?;
                    recovery.iter().try_for_each(|recovery| writeln!(out, "{machine}  {id}  {receiver}  recovery  {recovery}"))
                })
            })?;
            silences.iter().try_for_each(|silence| writeln!(out, "{machine}  {silence}"))
        })
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("{}", machines.iter().format_with("", |(machine, silence), out| out(&format_args!("{machine}  {silence}\n"))))]
pub struct AlertSilenceReport {
    pub machines: BTreeMap<Name, Silence>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[display("{machine}  {}  acknowledged\n", alert.id)]
pub struct AlertAcknowledgeReport {
    pub machine: Name,
    pub alert: Occurrence,
}

// --- [JUDGMENTS]

#[derive(Debug)]
pub struct Dispatch {
    pub ended: BTreeMap<String, String>,
    pub receiver: Option<Receiver>,
    pub timeout: Duration,
}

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
    pub async fn alerts(&self, machine: Option<&Name>, active: bool, since: Option<Timestamp>, limit: Option<NonZero<u32>>) -> Result<(AlertListReport, Vec<DeploymentError>), DeploymentError> {
        let limit = limit.unwrap_or(const { NonZero::new(100).unwrap() });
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
            let unknown = || DeploymentError::Destination { name: occurrence.to_string(), reason: "no firing alert has this occurrence ID".to_owned() };
            DeploymentError::all(unread).err().unwrap_or_else(unknown)
        })
    }
}

// --- [EVALUATION]

impl Operator<'_> {
    pub async fn judge_alerts(&self, history: &Path, through: Timestamp, dispatch: Option<Dispatch>) -> Result<(ThresholdReport, Vec<DeploymentError>), DeploymentError> {
        let (telemetry, monitoring) = (TelemetryStore::new(history), MonitoringStore::new(history));
        let definition = format!("{}/{}/manual/metrics", self.document.backend, self.name());
        let judging = async || {
            let ended = dispatch.as_ref().map(|dispatch| &dispatch.ended).filter(|subject| !subject.is_empty());
            let ending = ended.map(|labels| Evaluation::<()> { coverage: Coverage::Only(labels.clone()), ..Evaluation::default() });
            OptionFuture::from(ending.as_ref().map(|ending| monitoring.observe(&definition, ending, through, &[]))).await.transpose()?;
            let origin = self.origin();
            let metrics = self.environment.alerts.iter().map(|alert| metric(alert, &origin)).collect::<Vec<_>>();
            let (evaluation, unread) = monitoring.evaluate_metrics(&definition, &metrics, &telemetry, through).await?;
            DeploymentError::all(unread.into_iter().map(DeploymentError::from))?;
            Ok::<_, DeploymentError>(evaluation)
        };
        let evaluation = self.run.bounded(judging).await?;
        let telling = dispatch.map(async |Dispatch { receiver, timeout, .. }| {
            let telling = async || {
                let (receivers, refused) = match receiver {
                    Some(receiver) => (vec![receiver], Vec::new()),
                    None => self.alert_receivers(timeout).await,
                };
                let told = self.run.tell(&monitoring, &definition, &evaluation, through, &receivers).await;
                DeploymentError::all(refused.into_iter().chain(told.err()))
            };
            self.run.bounded(telling).await
        });
        let failure = OptionFuture::from(telling).await.and_then(Result::err);
        Ok((ThresholdReport(evaluation.alerts), failure.into_iter().collect()))
    }

    async fn alert_receivers(&self, timeout: Duration) -> (Vec<Receiver>, Vec<DeploymentError>) {
        let needs_secrets = self.environment.alert_receivers().any(|receiver| receiver.variables().next().is_some());
        let (secrets, unread) = match Secrets::application_if(self.document, Some(self.environment), self.host, needs_secrets).await {
            Ok(secrets) => (secrets, None),
            Err(source) => (Secrets::default(), Some(DeploymentError::from(source))),
        };
        let (receivers, refused): (Vec<_>, Vec<_>) = receivers(self.environment.alert_receivers(), &secrets.names, timeout).partition_result();
        (receivers, unread.into_iter().chain(refused).collect())
    }
}

impl Run {
    pub(crate) async fn tell<Evidence: Serialize>(
        &self,
        store: &MonitoringStore,
        definition: &str,
        evaluation: &Evaluation<Evidence>,
        through: Timestamp,
        receivers: &[Receiver],
    ) -> Result<(), DeploymentError> {
        store.observe(definition, evaluation, through, receivers).await?;
        let report = store.deliver_to(definition, receivers, Timestamp::now()).await?;
        report.resent.into_iter().for_each(|resend| self.progressed(Progress::Resend(resend)));
        DeploymentError::all(report.failures.into_iter().map(|failure| DeploymentError::foreign(failure.source.kind().into(), failure)))
    }
}
