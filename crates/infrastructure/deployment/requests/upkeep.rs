use core::fmt::{self, Display, Formatter};

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;

use super::declared;
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::upkeep::MaintenanceReport;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

impl Display for MaintenanceReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        match self.window {
            Some(window) => writeln!(out, "{} maintenance in {} from {} to {}", if self.open { "Open" } else { "Last" }, self.environment, window.opens, window.closes)?,
            None => writeln!(out, "{} has no open maintenance window", self.environment)?,
        }
        self.hosts.iter().try_for_each(|host| writeln!(out, "  {} returned at {}{}", host.machine, host.completed, if host.rebooted { " after reboot" } else { "" }))?;
        self.pending.as_ref().map_or(Ok(()), |pending| writeln!(out, "  Maintenance is pending on {pending}"))?;
        self.deferred.iter().try_for_each(|(machine, reason)| writeln!(out, "  Deferred {machine}. {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn maintain(request: Maintenance, lifetime: &Run, host: &Host) -> Result<(MaintenanceReport, Option<DeploymentError>), DeploymentError> {
    declared(lifetime, host, Some(&request.environment), async |run, document| crate::upkeep::maintain(run, document, &request.environment, host, true).await).await
}
