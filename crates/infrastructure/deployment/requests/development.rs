use core::pin::pin;
use std::path::PathBuf;

use clap::ValueHint;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zirbana::project::Document;
use zirbana_configuration::Written;

use super::{Project, Reply, declared, defined};
use crate::development::edits::Edits;
use crate::development::{Session, checkouts, cleanup};
use crate::disclosure::Printable;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::{Definition, DeploymentError};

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

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
#[schemars(with = "Document")]
pub enum Evaluated<'source> {
    #[display("{}", String::from_utf8_lossy(_0.bytes()))]
    Document(#[serde(serialize_with = "document")] &'source Definition),
    #[display("{_0}\n")]
    Schema(Value),
}

impl Printable for Evaluated<'_> {}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SESSION]

pub(super) async fn up(_: Up, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Up>) -> Result<(), DeploymentError> {
    let edits = lifetime.bounded(async || Ok::<_, DeploymentError>(Edits::open(&host.root).await)).await?;
    declared(lifetime, host, None, async |run, document| {
        let session = Box::pin(Session::start(run, document, host)).await?;
        let unlimited = lifetime.unlimited();
        let mut following = pin!(session.follow(lifetime, host, edits, reply));
        tokio::select! {
            result = &mut following => result,
            () = crate::workloads::drive_local(&unlimited, &document.backend, host, true) => following.await,
        }
    })
    .await
}

// --- [CONFIGURATION]

fn document<S: Serializer>(definition: &Definition, serializer: S) -> Result<S::Ok, S::Error> { definition.document().serialize(serializer) }

pub(super) async fn config(Config { schema }: Config, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Config>) -> Result<(), DeploymentError> {
    if schema { reply.send(&Evaluated::Schema(Document::schema().to_value())) } else { defined(lifetime, host, async |_, definition| reply.send(&Evaluated::Document(definition))).await }
}

pub(super) const fn config_project(config: &Config) -> Project { if config.schema { Project::Directory } else { Project::Required } }

pub(super) async fn generate(_: Generate, lifetime: &Run, host: &Host) -> Result<Written, DeploymentError> {
    declared(lifetime, host, None, async |run, document| run.bounded(async || crate::configuration::write(document, &document.apps, host, run.parallel).await).await).await
}

// --- [CHECKOUTS]

pub(super) async fn prune(Prune { system }: Prune, run: &Run, host: &Host, reply: &mut dyn Reply<Prune>) -> Result<(), DeploymentError> {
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

pub(super) const fn rebind_project(request: &Rebind) -> Project {
    match request.folder {
        Some(_) => Project::Directory,
        None => Project::Optional,
    }
}

pub(super) async fn rebind(Rebind { engine, folder }: Rebind, run: &Run, host: &Host) -> Result<checkouts::Rebound, DeploymentError> {
    let folder = match folder {
        Some(folder) => {
            let path = host.root.join(folder);
            zirbana_filesystem::existing(fs_err::tokio::canonicalize(&path).await)?.unwrap_or_else(|| path.components().collect())
        }
        None => host.root.clone(),
    };
    run.bounded(async || checkouts::rebind(host, &folder, &engine, run.parallel).await).await
}
