use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;

use super::{Reply, declared, report_variants};
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Rotate {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(value_name = "ADDRESS", help = "The installed services, apps or machines to rotate. Defaults to every supported credential")]
    #[serde(default)]
    pub addresses: Vec<Address>,
    #[arg(long, help = "Resume or retrieve the recorded rotation by ID")]
    pub id: Option<Uuid>,
    #[arg(long, help = "Carry the plan out")]
    #[serde(default)]
    pub apply: bool,
    #[arg(long, help = "Let the programs that the plan names stop while they get their new login")]
    #[serde(default)]
    pub interrupt: bool,
    #[arg(long, conflicts_with = "addresses", help = "Return to the former logins and end the new ones, for as long as no former login has ended")]
    #[serde(default)]
    pub withdraw: bool,
}

report_variants!(RotateReport { Plan(Plan), Rotated(Rotated) });

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn rotate(Rotate { environment, addresses, id, apply, interrupt, withdraw }: Rotate, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Rotate>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let requested = Requested { addresses: addresses.into_iter().collect(), id, interrupt, withdraw };
        if !apply {
            let plan = Box::pin(crate::rotation::plan(run, document, host, &environment, requested)).await?;
            let sent = reply.send(&RotateReport::Plan(&plan)).err();
            return DeploymentError::all(sent.into_iter().chain(plan.failures()));
        }
        let (rotation, failure) = Box::pin(crate::rotation::rotate(run, document, host, &environment, requested)).await?;
        let sent = reply.send(&RotateReport::Rotated(&rotation)).err();
        let unsupported = rotation.unsupported.iter().map(|(address, reason)| refused(address, reason.as_str()));
        DeploymentError::all(sent.into_iter().chain(failure).chain(unsupported))
    })
    .await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::rotation::{Plan, Requested, Rotated};
