use core::fmt;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::project::Document;

use super::{Reply, declared, defined};
use crate::DeploymentError;
use crate::development::Session;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Up {}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[arg(long, help = "Print the engine's definition schema")]
    #[serde(skip)]
    pub schema: bool,
}

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Generate {}

#[derive(Debug, Serialize, derive_more::Display)]
#[serde(transparent)]
#[display("{_0}\n")]
struct Json(Value);

#[derive(Debug, Serialize)]
struct GeneratedFiles {
    files: Vec<PathBuf>,
}

impl fmt::Display for GeneratedFiles {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.files.iter().try_for_each(|path| writeln!(out, "{}", path.display())) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn up(_: Up, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, None, async |run, document| {
        let session = Box::pin(Session::start(run, document, host)).await?;
        match reply.send(&session) {
            Ok(()) => session.hold(run).await,
            unsent => session.finish(unsent).await,
        }
    })
    .await
}

pub(super) async fn config(Config { schema }: Config, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    if schema { reply.send(&Json(Document::schema().to_value())) } else { defined(lifetime, host, async |_, definition| reply.send(&Json(definition.value()?))).await }
}

pub(super) async fn generate(_: Generate, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, None, async |run, document| reply.send(&GeneratedFiles { files: run.bounded(async || crate::configuration::write(&document.backend, &document.apps, host).await).await? }))
        .await
}
