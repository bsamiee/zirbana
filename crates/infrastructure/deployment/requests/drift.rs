use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::plan::drift;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Drift {
    #[arg(help = "The named environment")]
    pub environment: Name,
}

impl Operation for Drift {
    type Answer<'answer> = Single<drift::Report>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let report = drift::observe(run, document, &environment, host).await?;
            reply.send_partial(report, |report| (!report.unread.is_empty()).then_some(DeploymentError::Unresolved("drift observations")))
        })
        .await
    }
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

impl Operation for Inventory {
    type Answer<'answer> = Single<drift::Inventory>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, undeclared } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let mut inventory = drift::inventory(run, document, &environment, host).await?;
            inventory.objects.retain(|object| !undeclared || object.address.is_none());
            reply.send_partial(inventory, |inventory| (!inventory.unread.is_empty()).then_some(DeploymentError::Unresolved("account inventory")))
        })
        .await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    drift: Read Drift, "Compare declared, recorded and observed resources and report differences";
    inventory: Read Inventory, "List objects visible in the environment's configured accounts";
}
