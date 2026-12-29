use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;

use super::{Reply, declared};
use crate::DeploymentError;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Drift {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "List only objects with no matching declaration")]
    #[serde(default)]
    pub undeclared: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observe(Drift { environment }: Drift, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Drift>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let report = crate::plan::drift::observe(run, document, &environment, host).await?;
        reply.send_partial(report, |report| (!report.unread.is_empty()).then_some(DeploymentError::Unresolved("drift observations")))
    })
    .await
}

pub(super) async fn inventory(Inventory { environment, undeclared }: Inventory, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Inventory>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let mut inventory = crate::plan::drift::inventory(run, document, &environment, host).await?;
        inventory.objects.retain(|object| !undeclared || object.address.is_none());
        reply.send_partial(inventory, |inventory| (!inventory.unread.is_empty()).then_some(DeploymentError::Unresolved("account inventory")))
    })
    .await
}
