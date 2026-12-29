use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;

use super::{Reply, declared};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::storage::refused;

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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn rotate(Rotate { environment, addresses, id }: Rotate, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Rotate>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let (rotation, failure) = Box::pin(crate::rotation::rotate(run, document, host, &environment, addresses.into_iter().collect(), id)).await?;
        reply.send_partial(rotation, |result| failure.into_iter().chain(result.unsupported.into_iter().map(|(address, reason)| refused(&address, reason))))
    })
    .await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::rotation::Rotated;
