use core::num::NonZero;

use jiff::Timestamp;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana_monitoring::alerts::Silence;

use super::{Assignment, At, Moment, Partial, Unary, operations, request};
use crate::DeploymentError;

// --- [TYPES] ---------------------------------------------------------------------------

#[request(environment)]
pub struct AlertList {
    #[arg(long, help = "Read the alert history of this machine in place of the first shared store that answers")]
    pub machine: Option<Name>,
    #[arg(long, help = "List firing alerts")]
    #[serde(default)]
    pub active: bool,
    #[arg(long, help = "Read alerts evaluated at or after this time")]
    pub since: Option<Moment>,
    #[arg(long, help = "Maximum number of alerts per machine. Defaults to 100")]
    pub limit: Option<NonZero<u32>>,
}

#[request(environment)]
pub struct AlertSilence {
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
    pub subject: Vec<Assignment<String, String>>,
    #[arg(long, help = "Reason for the silence")]
    pub reason: Option<String>,
}

impl Unary for AlertSilence {
    type Answer = Partial<AlertSilenceReport>;

    async fn answer(self, operator: At<'_, Self>) -> Result<Partial<AlertSilenceReport>, DeploymentError> {
        let Self { machine, duration, scope, rule, subject, reason, .. } = self;
        let created = Timestamp::now();
        let until = created.saturating_add(core::time::Duration::from(duration)).unwrap_or(Timestamp::MAX);
        let subject = subject.into_iter().map(|Assignment(name, value)| (name, value)).collect();
        operator.silence_alerts(machine.as_ref(), Silence { definition: scope.unwrap_or_default(), rule, subject, until, created, reason }).await.map(Into::into)
    }
}

#[request(environment)]
pub struct AlertAcknowledge {
    #[arg(help = "The occurrence ID shown by alert list")]
    pub occurrence: Uuid,
    #[arg(long, help = "Machine that holds the occurrence. Defaults to the first that answers and knows it")]
    pub machine: Option<Name>,
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    alert list: Read AlertList(machine, active, since, limit) = operator.alerts(machine.as_ref(), active, since.map(|Moment(at)| at), limit) => Partial<AlertListReport>,
        "List firing and recovered alerts and active silences";
    alert silence: Change AlertSilence, "Silence notifications for matching alerts until a stated time";
    alert acknowledge: Change AlertAcknowledge(machine, occurrence) = operator.acknowledge_alert(machine.as_ref(), occurrence) => AlertAcknowledgeReport, "Acknowledge a firing alert occurrence";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::observation::alerts::{AlertAcknowledgeReport, AlertListReport, AlertSilenceReport};
