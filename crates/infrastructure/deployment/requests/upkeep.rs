use core::fmt::{self, Display, Formatter};

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::releases::machines::updates::{MaintenanceReport, maintain};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

impl Operation for Maintenance {
    type Answer<'answer> = Single<MaintenanceReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        let (report, failures) = declared(lifetime, host, Some(&environment), async |run, document| maintain(run, document, &environment, host).await).await?;
        reply.send_partial(report, |_| failures)
    }
}

impl Display for MaintenanceReport {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        match self.window {
            Some(window) => writeln!(out, "Maintenance in {} from {} to {}", self.environment, window.opens, window.closes)?,
            None => writeln!(out, "{} has no open maintenance window", self.environment)?,
        }
        self.hosts.iter().try_for_each(|(machine, update)| writeln!(out, "  {machine} was {update}"))?;
        self.pending.as_ref().map_or(Ok(()), |pending| writeln!(out, "  Maintenance is pending on {pending}"))?;
        self.deferred.iter().try_for_each(|(machine, reason)| writeln!(out, "  Deferred {machine}. {reason}"))
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    maintain: Change Maintenance, "Apply pending host updates during the declared maintenance window";
}
