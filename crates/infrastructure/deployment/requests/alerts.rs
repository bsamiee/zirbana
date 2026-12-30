use core::{fmt, num::NonZero};

use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana_monitoring::alerts::{AlertState, History, Occurrence, Silence};

use super::telemetry::Attribute;
use super::{Answered, Moment, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::observation::monitoring::{self, Message, Request};
use crate::operator::Operator;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertList {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Read the alert history of this machine in place of the first shared store that answers")]
    pub machine: Option<Name>,
    #[arg(long, help = "List firing alerts")]
    #[serde(default)]
    pub active: bool,
    #[arg(long, help = "Read alerts evaluated at or after this time")]
    pub since: Option<Moment>,
    #[arg(long, help = "Maximum number of alerts per machine")]
    pub limit: Option<NonZero<u32>>,
}

impl Operation for AlertList {
    type Answer<'answer> = Single<AlertListReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine, active, since, limit } = self;
        let message = Request::List { active, since: since.map(|moment| moment.0), limit: limit.unwrap_or(const { NonZero::new(100).unwrap() }) };
        let (report, failures) = answer(&environment, machine.as_ref(), message.into(), lifetime, host, |machines, unread| AlertListReport { machines, unread }).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertSilence {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Silence alerts on this machine alone")]
    pub machine: Option<Name>,
    #[arg(long = "for", help = "Time the silence lasts")]
    pub duration: Duration,
    #[arg(long, value_name = "PATH", help = "Silence what lies within this path, such as shop/production/web/routes. Reports of alerts have it as `definition`")]
    pub scope: Option<String>,
    #[arg(long, help = "Match only this alert rule")]
    pub rule: Option<String>,
    #[arg(long, value_name = "NAME=VALUE", help = "Require this attribute on the alert subject")]
    #[serde(default)]
    pub subject: Vec<Attribute>,
    #[arg(long, help = "Reason for the silence")]
    pub reason: Option<String>,
}

impl Operation for AlertSilence {
    type Answer<'answer> = Single<AlertSilenceReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine, duration, scope, rule, subject, reason } = self;
        let created = Timestamp::now();
        let until = created.saturating_add(core::time::Duration::from(duration)).unwrap_or(Timestamp::MAX);
        let subject = subject.into_iter().map(|Attribute(key, value)| (key, value)).collect();
        let message = Request::Silence(Silence { definition: scope.unwrap_or_default(), rule, subject, until, created, reason });
        let (report, failures) = answer(&environment, machine.as_ref(), message.into(), lifetime, host, |machines, unread| AlertSilenceReport { machines, unread }).await?;
        reply.send_partial(report, |_| failures)
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertAcknowledge {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The occurrence ID shown by alert list")]
    pub occurrence: Uuid,
    #[arg(long, help = "Machine that holds the occurrence. Defaults to the first that answers and knows it")]
    pub machine: Option<Name>,
}

impl Operation for AlertAcknowledge {
    type Answer<'answer> = Single<AlertAcknowledgeReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine, occurrence } = self;
        let message = Message::from(Request::Acknowledge { occurrence });
        reply.send(
            &declared(lifetime, host, Some(&environment), async |run, document| {
                let named = crate::definition::target::environment(document, &environment)?;
                let operator = Operator::connecting(run, document, Some(named), host);
                let answers = monitoring::on_monitors::<Option<Occurrence>>(run, &operator, named, machine.as_ref(), &message).await?;
                let (known, failures): (Vec<_>, Vec<_>) = answers.into_iter().map(|(machine, answer)| answer.map(|alert| Some(AlertAcknowledgeReport { machine, alert: alert? }))).partition_result();
                known.into_iter().flatten().next().ok_or_else(|| {
                    let missing = DeploymentError::Destination { name: occurrence.to_string(), reason: "no firing alert has this occurrence ID".to_owned() };
                    DeploymentError::all(failures).err().unwrap_or(missing)
                })
            })
            .await?,
        )
    }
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
        self.machines.iter().try_for_each(|(machine, History { alerts, silences })| {
            alerts.iter().try_for_each(|Occurrence { id, alert, severity, state, opened, through, acknowledged, evidence, recipients }| {
                write!(out, "{machine}  {id}  {severity}  {}  {}  opened {opened}  ", alert.definition, alert.rule)?;
                match state {
                    AlertState::Clear => write!(out, "recovered {through}"),
                    AlertState::Undetermined => out.write_str("open, latest reading undetermined"),
                    AlertState::Firing => out.write_str("firing"),
                }?;
                acknowledged.iter().try_for_each(|at| write!(out, "  acknowledged {at}"))?;
                let subject = alert.subject.iter().format_with(" ", |(key, value), output| output(&format_args!("{key}={value}")));
                writeln!(out, "  {subject}")?;
                match crate::changes::comparison::Difference::deserialize(evidence) {
                    Ok(difference) => difference.fields.iter().try_for_each(|field| writeln!(out, "  {field}")),
                    Err(_) => writeln!(out, "  {evidence}"),
                }?;
                recipients.iter().try_for_each(|recipient| {
                    recipient.deliveries().try_for_each(|(is_firing, delivery)| {
                        let transition = if is_firing { "firing" } else { "recovery" };
                        writeln!(out, "{machine}  {id}  {}  {transition}  {}{}", recipient.route.receiver, delivery.state, delivery.progress())
                    })
                })
            })?;
            silences.iter().try_for_each(|silence| writeln!(out, "{machine}  {silence}"))
        })?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}  {}", unread.machine, unread.reason))
    }
}

impl fmt::Display for AlertSilenceReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.machines.iter().try_for_each(|(machine, silence)| writeln!(out, "{machine}  {silence}"))?;
        self.unread.iter().try_for_each(|unread| writeln!(out, "{}  {}", unread.machine, unread.reason))
    }
}

impl fmt::Display for AlertAcknowledgeReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "{}  {}  acknowledged", self.machine, self.alert.id) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn answer<T: serde::de::DeserializeOwned, A>(
    environment: &Name,
    machine: Option<&Name>,
    message: Message,
    lifetime: &Run,
    host: &Host,
    build: impl FnOnce(Vec<(Name, T)>, Vec<Unread>) -> A,
) -> Result<(A, Vec<DeploymentError>), DeploymentError> {
    declared(lifetime, host, Some(environment), async |run, document| {
        let named = crate::definition::target::environment(document, environment)?;
        let operator = Operator::connecting(run, document, Some(named), host);
        let reports = monitoring::on_monitors(run, &operator, named, machine, &message).await?;
        let (machines, failed): (_, Vec<_>) = reports.into_iter().partition_map(|(name, answer)| match answer {
            Ok(answer) => Either::Left((name, answer)),
            Err(error) => Either::Right((Unread { machine: name, reason: error.to_string() }, error)),
        });
        let (unread, failures) = failed.into_iter().unzip();
        Ok((build(machines, unread), failures))
    })
    .await
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    alert list: Read AlertList, "List firing and recovered alerts and active silences";
    alert silence: Change AlertSilence, "Silence notifications for matching alerts until a stated time";
    alert acknowledge: Change AlertAcknowledge, "Acknowledge a firing alert occurrence";
}
