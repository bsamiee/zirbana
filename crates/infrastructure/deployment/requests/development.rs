use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::ValueHint;
use futures::future::OptionFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::Address;
use zirbana_configuration::Written;
use zirbana_placement::selection::Target;

use super::{Project, Reply, declared, defined};
use crate::DeploymentError;
use crate::definition::Definition;
use crate::definition::disclosure::Printable;
use crate::development::environment::Scope;
use crate::development::{self, checkouts, cleanup, copies};
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Up {
    #[arg(value_name = "ADDRESS", help = "What to start, with everything it needs, such as app:shop, app:shop/process:web, container:search or app:shop/database:db. Everything by default")]
    #[schemars(description = "Addresses of the apps, processes, containers, daemons and resources to start, with everything they need. Everything by default")]
    #[serde(default)]
    pub names: Vec<Address>,
    #[arg(long, help = "Let scheduled work run in a checkout that holds a copy")]
    #[schemars(description = "Let scheduled processes, daemons and queues run in a checkout that holds a copy, from their next time on")]
    #[serde(default)]
    pub schedules: bool,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct CopyData {
    #[arg(value_name = "SOURCE", value_hint = ValueHint::DirPath, help = "Folder of another checkout of this backend, such as ../main, or an environment with sanitized archives, such as production")]
    pub source: CopyFrom,
    #[arg(long, value_name = "ADDRESS", help = "What to copy, such as app:shop/database:db or volume:uploads. Every database, key-value store and bucket by default")]
    #[schemars(description = "Addresses of the databases, key-value stores, buckets and volumes to copy. Everything but volumes by default")]
    #[serde(default)]
    pub resource: Vec<Address>,
    #[arg(long, help = "Give up the data that this checkout already holds in what is copied")]
    #[serde(default)]
    pub replace: bool,
    #[arg(long, value_name = "TIME", help = "Remove all data of this checkout after this time, such as 7d. Kept by default")]
    #[schemars(description = "Time after which all data of this checkout is removed. Kept by default")]
    pub expire: Option<Duration>,
    #[arg(long, help = "Let scheduled work run in the copy too, which can repeat what the original does")]
    #[serde(default)]
    pub schedules: bool,
}

#[derive(Debug, Clone, Deserialize, JsonSchema, derive_more::Display)]
#[serde(from = "String")]
#[schemars(with = "String", description = "Folder of another checkout of this backend, relative to this one, or the name of an environment with sanitized archives")]
pub enum CopyFrom {
    #[display("{}", _0.display())]
    Checkout(PathBuf),
    Environment(Name),
}

impl From<String> for CopyFrom {
    fn from(source: String) -> Self { source.parse().map_or_else(|_| Self::Checkout(source.into()), Self::Environment) }
}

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

pub(super) async fn up(Up { names, schedules }: Up, run: &Run, host: &Host, reply: &mut dyn Reply<Up>) -> Result<(), DeploymentError> {
    let starting = schedules.then(|| declared(run, host, None, async |run, document| copies::start_schedules(run, document, host).await));
    OptionFuture::from(starting).await.transpose()?;
    let targets = names.into_iter().map(Target::Component).collect::<BTreeSet<_>>();
    let scope = Scope::Session(Some(targets).filter(|targets| !targets.is_empty()));
    Box::pin(development::up(run, host, scope, &mut |update| reply.send(update))).await
}

pub(super) async fn copy(request: CopyData, run: &Run, host: &Host) -> Result<copies::Copied, DeploymentError> {
    defined(run, host, async |run, definition| Box::pin(copies::copy(run, definition, host, request)).await).await
}

// --- [CONFIGURATION]

fn document<S: Serializer>(definition: &Definition, serializer: S) -> Result<S::Ok, S::Error> { definition.document().serialize(serializer) }

pub(super) async fn config(Config { schema }: Config, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Config>) -> Result<(), DeploymentError> {
    if schema { reply.send(&Evaluated::Schema(Document::schema().to_value())) } else { defined(lifetime, host, async |_, definition| reply.send(&Evaluated::Document(definition))).await }
}

pub(super) const fn config_project(config: &Config) -> Project { if config.schema { Project::Directory } else { Project::Required } }

pub(super) async fn generate(_: Generate, lifetime: &Run, host: &Host) -> Result<Written, DeploymentError> {
    declared(lifetime, host, None, async |run, document| run.bounded(async || crate::definition::configuration::write(document, &document.apps, host, run.parallel).await).await).await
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
