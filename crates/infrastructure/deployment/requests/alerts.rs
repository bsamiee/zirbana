use core::{fmt, num::NonZero};

use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana_monitoring::storage::lifecycle::{Occurrence, Silence};

use super::telemetry::Attribute;
use super::{Moment, declared};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::monitoring::{self, History, Message};
use crate::operator::Operator;
use crate::plan;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertList {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Read the alert history of this machine")]
    pub machine: Option<Name>,
    #[arg(long, help = "List firing alerts")]
    #[serde(default)]
    pub active: bool,
    #[arg(long, help = "Read alerts evaluated at or after this time")]
    pub since: Option<Moment>,
    #[arg(long, help = "Maximum number of alerts per machine")]
    pub limit: Option<NonZero<u32>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertSilence {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Silence alerts on this machine")]
    pub machine: Option<Name>,
    #[arg(long = "for", help = "Time the silence lasts")]
    pub duration: Duration,
    #[arg(long, help = "Restrict the silence to a definition or its descendants")]
    pub definition: Option<String>,
    #[arg(long, help = "Match only this alert rule")]
    pub rule: Option<String>,
    #[arg(long, value_name = "NAME=VALUE", help = "Require this attribute on the alert subject")]
    #[serde(default)]
    pub subject: Vec<Attribute>,
    #[arg(long, help = "Reason for the silence")]
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertAcknowledge {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The occurrence ID shown by alert list")]
    pub occurrence: String,
    #[arg(long, help = "Machine that holds the occurrence")]
    pub machine: Name,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AlertListReport {
    pub machines: Vec<(Name, History)>,
    pub unread: Vec<Unread>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AlertSilenceReport {
    pub machines: Vec<(Name, Silence)>,
    pub unread: Vec<Unread>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Unread {
    pub machine: Name,
    pub reason: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AlertAcknowledgeReport {
    pub machine: Name,
    pub alert: Occurrence,
}

impl fmt::Display for AlertListReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(machine, History { alerts, deliveries, silences })| {
            alerts.iter().try_for_each(|held| {
                write!(out, "{machine}  {}  {}  {}  {}  opened {}  ", held.id, held.severity, held.alert.definition, held.alert.rule, held.opened)?;
                match (held.recovered, held.firing) {
                    (Some(at), _) => write!(out, "recovered {at}"),
                    (None, None) => out.write_str("open, latest reading undetermined"),
                    (None, Some(_)) => out.write_str("firing"),
                }?;
                held.acknowledged.iter().try_for_each(|at| write!(out, "  acknowledged {at}"))?;
                let subject = held.alert.subject.iter().format_with(" ", |(key, value), output| output(&format_args!("{key}={value}")));
                writeln!(out, "  {subject}")?;
                match crate::drift::Difference::deserialize(&held.evidence) {
                    Ok(difference) => difference.fields.iter().try_for_each(|field| writeln!(out, "  {field}")),
                    Err(_) => writeln!(out, "  {}", held.evidence),
                }
            })?;
            deliveries.iter().try_for_each(|held| {
                let phase = if held.firing { "firing" } else { "recovery" };
                write!(out, "{machine}  {}  {}  {phase}  ", held.occurrence, held.receiver)?;
                match (held.accepted, held.suppressed, held.retry_at) {
                    (Some(at), ..) => write!(out, "accepted {at}"),
                    (_, Some(at), _) => write!(out, "suppressed {at}"),
                    (_, _, Some(at)) => write!(out, "pending {at}"),
                    _ => out.write_str("refused"),
                }?;
                write!(out, "{}", held.slack_progress())?;
                held.failure.iter().try_for_each(|failure| write!(out, "  {failure}"))?;
                writeln!(out)
            })?;
            silences.iter().try_for_each(|held| silence_line(out, machine, held))
        })?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}  {}", unread.machine, unread.reason))
    }
}

impl fmt::Display for AlertSilenceReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(machine, held)| silence_line(out, machine, held))?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}  {}", unread.machine, unread.reason))
    }
}

impl fmt::Display for AlertAcknowledgeReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "{}  {}  acknowledged", self.machine, self.alert.id) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn silence_line(out: &mut fmt::Formatter<'_>, machine: &Name, held: &Silence) -> fmt::Result {
    let subject = held.subject.iter().format_with(" ", |(key, value), output| output(&format_args!("{key}={value}")));
    let rule = held.rule.as_deref().unwrap_or("all rules");
    writeln!(out, "{machine}  {}  silenced until {}  {}  {rule}  {subject}  {}", held.id, held.until, held.definition, held.reason.as_deref().unwrap_or_default())
}

pub(super) async fn list(asked: AlertList, lifetime: &Run, host: &Host) -> Result<(AlertListReport, Vec<DeploymentError>), DeploymentError> {
    let AlertList { environment, machine, active, since, limit } = asked;
    let message = Message::List { active, since: since.map(|moment| moment.0), limit: limit.unwrap_or(const { NonZero::new(100).unwrap() }) };
    answer(&environment, machine.as_ref(), &message, lifetime, host, |machines, unread| AlertListReport { machines, unread }).await
}

pub(super) async fn silence(asked: AlertSilence, lifetime: &Run, host: &Host) -> Result<(AlertSilenceReport, Vec<DeploymentError>), DeploymentError> {
    let AlertSilence { environment, machine, duration, definition, rule, subject, reason } = asked;
    let until = Timestamp::now().saturating_add(core::time::Duration::from(duration)).unwrap_or(Timestamp::MAX);
    let message = Message::Silence { definition: definition.unwrap_or_default(), rule, subject: subject.into_iter().map(|Attribute(key, value)| (key, value)).collect(), until, reason };
    answer(&environment, machine.as_ref(), &message, lifetime, host, |machines, unread| AlertSilenceReport { machines, unread }).await
}

pub(super) async fn acknowledge(asked: AlertAcknowledge, lifetime: &Run, host: &Host) -> Result<AlertAcknowledgeReport, DeploymentError> {
    let AlertAcknowledge { environment, machine, occurrence } = asked;
    let missing = || DeploymentError::Destination { name: occurrence.clone(), reason: format!("no firing alert with this occurrence ID on {machine}") };
    let message = Message::Acknowledge { occurrence: occurrence.clone() };
    declared(lifetime, host, Some(&environment), async |run, document| {
        let named = plan::environment(document, &environment)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let (_, answered) = monitoring::on_machines::<Option<Occurrence>>(run, &operator, named, Some(&machine), &message).await?.into_iter().next().ok_or_else(missing)?;
        Ok(AlertAcknowledgeReport { machine: machine.clone(), alert: answered?.ok_or_else(missing)? })
    })
    .await
}

async fn answer<T: serde::de::DeserializeOwned, A>(
    environment: &Name,
    machine: Option<&Name>,
    message: &Message,
    lifetime: &Run,
    host: &Host,
    build: impl FnOnce(Vec<(Name, T)>, Vec<Unread>) -> A,
) -> Result<(A, Vec<DeploymentError>), DeploymentError> {
    declared(lifetime, host, Some(environment), async |run, document| {
        let named = plan::environment(document, environment)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let reports = monitoring::on_machines(run, &operator, named, machine, message).await?;
        let (machines, failed): (_, Vec<_>) = reports.into_iter().partition_map(|(name, answer)| match answer {
            Ok(answer) => Either::Left((name, answer)),
            Err(error) => Either::Right((Unread { machine: name, reason: error.to_string() }, error)),
        });
        let (unread, failures) = failed.into_iter().unzip();
        Ok((build(machines, unread), failures))
    })
    .await
}
