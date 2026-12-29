use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::reference::LOCAL;

use super::{Reply, declared};
use crate::DeploymentError;
use crate::continuity::Database;
use crate::definition::target::Target;
use crate::host::{Host, Run};
use crate::services::postgres::indexes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Reindex {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[command(flatten)]
    pub database: Option<Database>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn reindex(Reindex { environment, database }: Reindex, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Reindex>) -> Result<(), DeploymentError> {
    declared(lifetime, host, environment.name(), async |run, document| {
        let rebuilt = Box::pin(indexes::rebuild(run, document, &environment, host, database.as_ref())).await?;
        reply.send_partial(rebuilt, |rebuilt| rebuilt.failures)
    })
    .await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::services::postgres::indexes::Rebuilt;
