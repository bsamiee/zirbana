use core::str::FromStr;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_with::DeserializeFromStr;
use zirbana::names::Name;
use zirbana::project::Document;

use crate::DeploymentError;
use crate::definition::{Definition, EvaluationError};
use crate::errors::Surrounding;
use crate::host::{DefinitionSource, Host, Run};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod alerts;
mod answers;
mod arguments;
pub mod backups;
pub mod clusters;
pub mod controller;
pub mod daemons;
pub mod databases;
pub mod development;
pub mod drift;
pub mod grants;
pub mod images;
pub mod installation;
pub mod machines;
pub mod previews;
pub mod promotion;
pub mod queues;
pub mod releases;
pub mod rollouts;
pub mod rotation;
pub mod runs;
pub mod state;
pub mod telemetry;
pub mod upkeep;
pub mod volumes;
pub mod workloads;

// --- [VALUES] --------------------------------------------------------------------------

pub const PROGRESS_PREFIX: &str = "\u{1e}";

// --- [TYPES] ---------------------------------------------------------------------------

#[diagnostic::on_unimplemented(
    message = "`{Self}` has no line in the table of an `operations!`",
    note = "an operation takes one line in its request module, `state inspect: Read Inspect, \"Read stored …\";`"
)]
pub trait Declaration {
    const NAME: &'static str;
    const ID: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect;
}

#[expect(async_fn_in_trait, reason = "Callers await an operation on the thread that started it, as its reply borrows their writer")]
pub trait Operation: Declaration + clap::Args + DeserializeOwned + JsonSchema + 'static {
    type Answer<'answer>: Answer;

    fn project(&self) -> Project { Project::Required }

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Read,
    Create,
    Change,
    Replace,
    Run,
}

#[derive(Debug, Clone, Copy)]
pub enum Project {
    Required,
    Optional,
    Directory,
}

impl Project {
    pub async fn resolve(self, directory: &Path, definition: &DefinitionSource) -> Result<PathBuf, DeploymentError> {
        let folder = fs_err::tokio::canonicalize(directory).await.map_err(|source| DeploymentError::from(source).during("resolve the project directory"))?;
        match self {
            Self::Required => definition.root(&folder).await?.ok_or_else(|| EvaluationError::Missing.into()),
            Self::Optional => definition.root(&folder).await.map(|root| root.unwrap_or(folder)),
            Self::Directory => Ok(folder),
        }
    }
}

pub trait Visitor {
    fn operation<O: Operation>(&mut self);
}

#[derive(Debug, Clone, Copy, Serialize, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An RFC 3339 timestamp or Unix seconds")]
pub struct Moment(pub Timestamp);

impl FromStr for Moment {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> { text.parse::<i64>().map_or_else(|_| text.parse(), Timestamp::from_second).map(Self) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn defined<T>(run: &Run, host: &Host, environment: Option<&Name>, work: impl AsyncFnOnce(&Run, &Definition) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let definition = Definition::load(run, host).await?;
    let worked = run.within(definition.document().timeout).connected(async |lifetime| work(lifetime, &definition).await).await;
    worked.map_err(|error| definition.with_source_in(error, environment).within(environment.map(|name| Surrounding::of(definition.document(), name))))
}

async fn declared<T>(lifetime: &Run, host: &Host, environment: Option<&Name>, work: impl AsyncFnOnce(&Run, &Document) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    defined(lifetime, host, environment, async |run, definition| work(run, definition.document()).await).await
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! report_variants {
    ($name:ident { $($(#[$attr:meta])* $variant:ident($output:ty)),+ $(,)? } $($recorded:ident)?) => {
        #[derive(Debug, serde::Serialize, schemars::JsonSchema, derive_more::Display, derive_more::From)]
        #[serde(tag = "kind", content = "value", rename_all = "camelCase")]
        pub enum $name<'answer> {
            $($(#[$attr])* $variant(&'answer $output),)+
            $(
                #[serde(untagged)]
                #[schemars(skip)]
                $recorded(&'answer crate::releases::runs::Rendered),
            )?
        }
    };
}

macro_rules! operations {
    ($($first:ident $($word:ident)*: $effect:ident $operation:ty, $about:literal;)+) => {
        $(impl $crate::requests::Declaration for $operation {
            const NAME: &'static str = concat!(stringify!($first) $(, " ", stringify!($word))*);
            const ID: &'static str = concat!(stringify!($first) $(, "-", stringify!($word))*);
            const ABOUT: &'static str = $about;
            const EFFECT: $crate::requests::Effect = $crate::requests::Effect::$effect;
        })+

        pub(super) fn each(visitor: &mut impl $crate::requests::Visitor) { $(visitor.operation::<$operation>();)+ }
    };
}

pub fn each(visitor: &mut impl Visitor) {
    installation::each(visitor);
    machines::each(visitor);
    clusters::each(visitor);
    development::each(visitor);
    access::each(visitor);
    releases::each(visitor);
    promotion::each(visitor);
    rollouts::each(visitor);
    runs::each(visitor);
    state::each(visitor);
    controller::each(visitor);
    rotation::each(visitor);
    images::each(visitor);
    grants::each(visitor);
    upkeep::each(visitor);
    daemons::each(visitor);
    workloads::each(visitor);
    previews::each(visitor);
    drift::each(visitor);
    databases::each(visitor);
    backups::each(visitor);
    queues::each(visitor);
    volumes::each(visitor);
    telemetry::each(visitor);
    alerts::each(visitor);
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use answers::{
    Answer, Answered, CapturedStream, CapturedText, Execution, Followed, Interruption, Invocation, Kind, List, OperationResult, Process, Repeated, Reply, Single, Streams, Surface, Watch, Watched,
    invoke, perform,
};
pub use arguments::{Place, Request};
pub(crate) use {operations, report_variants};
