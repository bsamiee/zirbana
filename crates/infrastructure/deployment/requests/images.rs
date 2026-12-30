use schemars::JsonSchema;
use serde::Deserialize;

use super::{Answered, Operation, Reply, Single, declared, operations};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::images::{self, ImageReport};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Images {
    #[arg(long, help = "Remove the images nothing needs. Without it, they are listed")]
    #[serde(default)]
    pub apply: bool,
}

impl Operation for Images {
    type Answer<'answer> = Single<ImageReport>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        declared(lifetime, host, None, async |run, document| {
            let report = Box::pin(images::review(run, document, host, self.apply)).await?;
            reply.send_partial(report, |report| report.failures())
        })
        .await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    images: Replace Images, "Show why each image of the backend stays in its registry, and remove those nothing needs";
}
