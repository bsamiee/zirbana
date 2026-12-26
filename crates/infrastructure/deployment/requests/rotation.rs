use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;

use super::{Reply, declared};
use crate::DeploymentError;
use crate::host::{Host, Run};
pub use crate::rotation::Rotated;
use crate::storage::refused;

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

pub(super) async fn rotate(Rotate { environment, addresses, id }: Rotate, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Rotate>) -> Result<(), DeploymentError> {
    let selected = addresses.into_iter().collect::<BTreeSet<_>>();
    declared(lifetime, host, Some(&environment), async |run, document| {
        let (rotation, failure) = Box::pin(crate::rotation::rotate(run, document, host, &environment, selected, id)).await?;
        reply.send_partial(rotation, |result| failure.into_iter().chain(result.unsupported.into_iter().map(|(address, reason)| refused(&address, reason))))
    })
    .await
}
