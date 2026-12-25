use core::fmt;
use std::borrow::Cow;
use std::path::PathBuf;

use clap::ValueHint;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zirbana::project::Document;
use zirbana_configuration::Written;

use super::{Reply, declared, defined};
use crate::DeploymentError;
use crate::development::edits::Edits;
use crate::development::{Session, checkouts, cleanup};
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct Up {}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct Config {
    #[arg(long, help = "Print the engine's definition schema")]
    #[serde(skip)]
    pub schema: bool,
}

#[expect(clippy::empty_structs_with_brackets, reason = "Tool arguments decode from a JSON object, which a unit struct refuses")]
#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct Generate {}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Prune {
    #[arg(long, help = "Prune the engine's system folder instead of the user's")]
    #[serde(default)]
    pub system: bool,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Rebind {
    #[arg(help = "ID of the Docker engine to give up with its data, as the refusal of another command names it")]
    pub engine: String,
    #[arg(long, value_name = "FOLDER", value_hint = ValueHint::DirPath, help = "Folder of the checkout, which can be deleted. Defaults to the project's folder")]
    pub folder: Option<PathBuf>,
}

#[derive(Debug, Serialize, derive_more::Display)]
#[serde(transparent)]
#[display("{text}")]
struct Evaluated<'text> {
    #[serde(skip)]
    text: Cow<'text, str>,
    value: Value,
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
struct GeneratedFiles(Written);

impl fmt::Display for GeneratedFiles {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.files.iter().try_for_each(|path| writeln!(out, "{}", path.display()))?;
        self.0.removed.iter().try_for_each(|path| writeln!(out, "removed {}", path.display()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn up(_: Up, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let edits = lifetime.bounded(async || Ok::<_, DeploymentError>(Edits::open(&host.root).await)).await?;
    declared(lifetime, host, None, async |run, document| Box::pin(Session::start(run, document, host)).await?.follow(lifetime, host, edits, reply).await).await
}

pub(super) async fn config(Config { schema }: Config, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    if schema {
        let value = Document::schema().to_value();
        return reply.send(&Evaluated { text: format!("{value}\n").into(), value });
    }
    defined(lifetime, host, async |_, definition| reply.send(&Evaluated { text: String::from_utf8_lossy(definition.bytes()), value: definition.value()? })).await
}

pub(super) async fn generate(_: Generate, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, None, async |run, document| {
        let written = run.bounded(async || crate::configuration::write(document, &document.apps, host, run.parallel).await).await?;
        reply.send(&GeneratedFiles(written))
    })
    .await
}

pub(super) async fn prune(Prune { system }: Prune, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let home = if system { EngineHome::System } else { EngineHome::User(&host.home) };
    let stop = CancellationToken::new();
    let mut collecting = Box::pin(cleanup::collect(home, &stop));
    let (removed, ended) = tokio::select! {
        biased;
        cancel = run.interrupted() => {
            stop.cancel();
            (collecting.await, Some(run.ended(cancel)))
        }
        removed = &mut collecting => (removed, None),
    };
    reply.send_partial(removed?, |removed| removed.failures.into_iter().chain(ended))
}

pub(super) async fn rebind(Rebind { engine, folder }: Rebind, run: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let folder = host.root.join(folder.unwrap_or_default()).components().collect::<PathBuf>();
    reply.send(&run.bounded(async || checkouts::rebind(host, &folder, &engine, run.parallel).await).await?)
}
