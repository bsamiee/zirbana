use core::fmt::{self, Display, Formatter};

use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_machine::maintenance::Resolution;

use super::declared;
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::upkeep::{MaintenanceReport, Mode};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, value_name = "INVOCATION", conflicts_with = "retry", help = "Record that this uncertain package command completed")]
    pub completed: Option<Uuid>,
    #[arg(long, value_name = "INVOCATION", help = "Retry this uncertain package command during an open window")]
    pub retry: Option<Uuid>,
}

impl Display for MaintenanceReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        match self.window {
            Some(window) => writeln!(out, "{} maintenance in {} from {} to {}", if self.open { "Open" } else { "Last" }, self.environment, window.opens, window.closes)?,
            None => writeln!(out, "{} has no open maintenance window", self.environment)?,
        }
        self.hosts.iter().try_for_each(|host| writeln!(out, "  {} returned at {}{}", host.machine, host.completed, if host.rebooted { " after reboot" } else { "" }))?;
        self.pending.as_ref().map_or(Ok(()), |pending| writeln!(out, "  Maintenance is pending on {pending}"))?;
        self.deferred.iter().try_for_each(|(machine, reason)| writeln!(out, "  Deferred {machine}. {reason}"))?;
        self.uncertain.map_or(Ok(()), |command| {
            let invocation = command.invocation;
            writeln!(out, "  After inspecting {}, run maintain {} with --completed {invocation} or --retry {invocation}", command.command, self.environment)
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn maintain(Maintenance { environment, completed, retry }: Maintenance, lifetime: &Run, host: &Host) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
    let mode = match (completed, retry) {
        (Some(id), None) => Mode::Resolve(id, Resolution::Completed),
        (None, Some(id)) => Mode::Resolve(id, Resolution::Retry),
        (None, None) => Mode::Follow,
        (Some(_), Some(_)) => return Err(DeploymentError::Reported("choose either completed or retry for the uncertain command".to_owned())),
    };
    declared(lifetime, host, Some(&environment), async |run, document| crate::upkeep::maintain(run, document, &environment, host, mode).await).await
}
