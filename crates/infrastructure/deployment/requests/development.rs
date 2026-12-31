#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a request that takes no option")]

use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::ValueHint;
use schemars::JsonSchema;
use serde::{Serialize, Serializer};
use serde_json::Value;
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::Address;
use zirbana_configuration::Written;
use zirbana_placement::selection;
use zirbana_terminal::process::ExitStatus;

use super::{Arguments, At, Folder, Kind, Operation, Partial, Project, Reply, Unary, operations, request};
use crate::definition::Definition;
use crate::definition::disclosure::Printable;
use crate::definition::target::Target;
use crate::development::copies::{Copied, CopyFrom, CopyRequest};
use crate::development::environment::Scope;
use crate::development::{self, Update, checkouts, cleanup};
use crate::host::paths::EngineHome;
use crate::releases::reviews::Rendered;
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

#[request(Project::Required)]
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

impl Operation for Up {
    type Report<'answer> = Update<'answer>;
    type Output = Update<'static>;

    const KIND: Kind = Kind::Watch { overlaps: true };

    async fn perform(self, Folder { run, host }: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        if self.schedules {
            Definition::load(run, host).await?.open(run, host, &Target::Local, async |context| context.start_schedules().await).await?;
        }
        let targets = self.names.into_iter().map(selection::Target::Component).collect::<BTreeSet<_>>();
        let mut report = |update: &Update<'_>| {
            reply.send(update)?;
            if update.session.settled {
                reply.settled();
            }
            Ok::<_, DeploymentError>(())
        };
        Box::pin(development::up(run, host, Scope::Session(Some(targets).filter(|targets| !targets.is_empty())), &mut report)).await?;
        Ok(Ok(ExitStatus::Exited(0)))
    }
}

#[request(Target::Local)]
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

#[request]
pub struct Config {
    #[arg(long, help = "Print the engine's definition schema")]
    #[serde(skip)]
    pub schema: bool,
}

impl Arguments for Config {
    type On = Project;

    fn on(&self) -> Project { if self.schema { Project::Directory } else { Project::Required } }
}

impl Unary for Config {
    type Answer = Evaluated;

    async fn answer(self, Folder { run, host }: At<'_, Self>) -> Result<Evaluated, DeploymentError> {
        if self.schema {
            return Ok(Evaluated::Schema(Document::schema().to_value()));
        }
        Definition::load(run, host).await.map(Box::new).map(Evaluated::Document)
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
#[schemars(with = "Document")]
pub enum Evaluated {
    #[display("{}", String::from_utf8_lossy(_0.bytes()))]
    Document(#[serde(serialize_with = "document")] Box<Definition>),
    #[display("{_0}\n")]
    Schema(Value),
}

impl Printable for Evaluated {}

#[request(Target::Local)]
pub struct Generate {}

#[request(Project::Directory)]
pub struct Prune {
    #[arg(long, help = "Prune the engine's system folder instead of the user's")]
    #[serde(default)]
    pub system: bool,
}

impl Unary for Prune {
    type Answer = Partial<Rendered<cleanup::Removed>>;

    async fn answer(self, Folder { run, host }: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let home = if self.system { EngineHome::System } else { EngineHome::User(&host.home) };
        let (removed, stopped) = Box::pin(cleanup::collect(home, run.interrupted())).await?;
        let ended = stopped.map(|cancel| run.ended(cancel));
        Partial::failing(removed, |removed| removed.failures.into_iter().chain(ended))
    }
}

#[request]
pub struct Rebind {
    #[arg(help = "ID of the Docker engine to give up with its data, as the refusal of another command names it")]
    pub engine: String,
    #[arg(long, value_name = "FOLDER", value_hint = ValueHint::DirPath, help = "Folder of the checkout, which can be deleted. Defaults to the project's folder")]
    pub folder: Option<PathBuf>,
}

impl Arguments for Rebind {
    type On = Project;

    fn on(&self) -> Project { if self.folder.is_some() { Project::Directory } else { Project::Optional } }
}

impl Unary for Rebind {
    type Answer = checkouts::Rebound;

    async fn answer(self, Folder { run, host }: At<'_, Self>) -> Result<checkouts::Rebound, DeploymentError> {
        let folder = host.root.join(self.folder.unwrap_or_default());
        let folder = zirbana_filesystem::existing(fs_err::tokio::canonicalize(&folder).await)?.unwrap_or_else(|| folder.components().collect());
        run.bounded(async || checkouts::rebind(run, host, &folder, &self.engine).await).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document<S: Serializer>(definition: &Definition, serializer: S) -> Result<S::Ok, S::Error> { definition.document().serialize(serializer) }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    up: Change Up, "Run the apps and their services locally, and follow edits";
    copy: Replace CopyData(source, resource, replace, expire, schedules) =
        context.copy(CopyRequest { source, resources: resource.into_iter().collect(), replace, expire: expire.map(Into::into), schedules }) => Copied,
        "Start this checkout with the data of another checkout, which goes on running, or with the sanitized data of an environment";
    config: Read Config, "Print the evaluated definition as JSON";
    generate: Change Generate() = context.generate(&context.document.apps) => Written, "Write each app's typed interface and list the files";
    prune: Replace Prune, "Remove what ended sessions, expired containers, deleted checkouts and unused engines left";
    rebind: Replace Rebind, "Give up a Docker engine that is gone, with its data, and bind the checkout to the one in use";
}
