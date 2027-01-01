use core::fmt::Display;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana_terminal::process::ExitStatus;

use crate::definition::disclosure::Printable;
use crate::definition::target::Target;
use crate::definition::{Definition, EvaluationError};
use crate::host::{DefinitionSource, Host, Run};
use crate::operator::{Context, Operator};
use crate::{Cancel, DeploymentError, during};

// --- [MODULES] -------------------------------------------------------------------------

mod answers;
mod arguments;
pub mod backups;
pub mod databases;
pub mod development;
pub mod environments;
pub mod machines;
pub mod programs;
pub mod releases;
pub mod state;
pub mod telemetry;
pub mod volumes;

// --- [VALUES] --------------------------------------------------------------------------

pub const PROGRESS_PREFIX: &str = "\u{1e}";

// --- [TYPES] ---------------------------------------------------------------------------

#[diagnostic::on_unimplemented(
    message = "`{Self}` is no operation of the engine",
    note = "an operation takes one row in the `operations!` of its request module, with its arguments, what it opens, the call it makes and its report"
)]
#[expect(async_fn_in_trait, reason = "Callers await an operation on the thread that started it, as its reply borrows their writer")]
pub impl(crate) trait Operation: clap::Args + DeserializeOwned + JsonSchema + 'static {
    const NAME: &'static str;
    const ID: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect;
    const KIND: Kind = Kind::Single;

    type Report<'answer>: Serialize + JsonSchema + Display + Printable;
    type Output: JsonSchema;

    fn project(&self) -> Project { Project::Required }

    async fn perform(self, folder: Folder<'_>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError>;
}

pub trait Visitor {
    fn operation<O: Operation>(&mut self);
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
pub struct Folder<'run> {
    pub(crate) run: &'run Run,
    pub(crate) host: &'run Host,
}

#[derive(Debug, Clone, Copy)]
pub enum Project {
    Required,
    Optional,
    Directory,
}

impl Project {
    async fn resolve(self, directory: &Path, definition: &DefinitionSource) -> Result<PathBuf, DeploymentError> {
        let folder = fs_err::tokio::canonicalize(directory).await.map_err(during("resolve the project directory"))?;
        match self {
            Self::Required => definition.root(&folder).await?.ok_or_else(|| EvaluationError::Missing.into()),
            Self::Optional => definition.root(&folder).await.map(|root| root.unwrap_or(folder)),
            Self::Directory => Ok(folder),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Run {
    pub async fn open<T>(&self, host: &Host, target: &Target, work: impl AsyncFnOnce(&Context<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        Definition::load(self, host).await?.open(self, host, target, work).await
    }

    pub async fn operate<T>(&self, host: &Host, environment: &Name, work: impl AsyncFnOnce(&Operator<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        Definition::load(self, host).await?.operate(self, host, environment, work).await
    }
}

impl Context<'_> {
    pub(crate) fn located(&self, error: DeploymentError) -> DeploymentError {
        let within = (!self.environment.is_local()).then(|| self.environment.id.name());
        let declared = |name: &Name| self.document.environments.find(name);
        let located = match self.positions {
            Some(positions) => error.map(|cause| {
                let environment = cause.environment().or(within).and_then(declared);
                cause.located(|refusal| positions.locate(self.document, environment, NEVec::new(refusal.clone())).first().clone())
            }),
            None => error,
        };
        located.within(within).of_preview(within.filter(|name| declared(name).is_none_or(|named| named.preview)))
    }
}

impl Definition {
    pub fn context<'run>(&'run self, run: &'run Run, host: &'run Host) -> Context<'run> { Context::new(run, host, self.document()).with_positions(Some(self.positions())) }

    pub async fn open<T>(&self, run: &Run, host: &Host, target: &Target, work: impl AsyncFnOnce(&Context<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let opening = async |run: &Run| {
            let context = self.context(run, host).at(target)?;
            work(&context).await.map_err(|error| context.located(error))
        };
        run.within(self.document().timeout).connected(opening).await
    }

    pub async fn operate<T>(&self, run: &Run, host: &Host, environment: &Name, work: impl AsyncFnOnce(&Operator<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        self.open(run, host, &Target::Named(environment.clone()), async |context| work(&context.operator(environment)?).await).await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! operations {
    (@place (subject, $($place:tt)+) () ($(#[$($rule:tt)+])* $subject:ident: $type:ty, $($fields:tt)*) $row:tt) => {
        $crate::requests::operations! { @place ($($place)+) ($(#[$($rule)+])* $subject: $type,) ($($fields)*) $row }
    };
    (@place ($group:ident: $members:ty, $($place:tt)+) () $after:tt $row:tt) => {
        $crate::requests::operations! { @place ($($place)+) (#[command(flatten)] #[serde(flatten)] $group: $members,) $after $row }
    };
    (@place (environment) $($rest:tt)+) => { $crate::requests::operations! { @place (environment, "The environment, such as production") $($rest)+ } };
    (@place (environment, $help:literal) $before:tt $after:tt $row:tt) => {
        $crate::requests::operations! { @emit [] [operate(&environment)] $before (#[arg(help = $help)] environment: ::zirbana::names::Name,) $after $row }
    };
    (@place (target) $before:tt $after:tt $row:tt) => {
        $crate::requests::operations! {
            @emit [] [open(&environment)] $before (
                #[arg(default_value = ::zirbana::reference::LOCAL, help = "The environment, such as production")] environment: $crate::requests::Target,
            ) $after $row
        }
    };
    (@place (Target::Local) $before:tt $after:tt $row:tt) => { $crate::requests::operations! { @emit [] [open(&$crate::requests::Target::Local)] $before () $after $row } };
    (@place (Project::$chosen:ident) $($rest:tt)+) => { $crate::requests::operations! { @place (Project, |_| $crate::requests::Project::$chosen) $($rest)+ } };
    (@place (Project, $project:expr) $before:tt $after:tt $row:tt) => { $crate::requests::operations! { @emit [$project] [] $before () $after $row } };
    (@emit [$($project:expr)?] $opens:tt
        ($($(#[$($before:tt)+])* $subject:ident: $subject_type:ty,)*) ($($(#[$($given:tt)+])* $part:ident: $part_type:ty,)*) ($($(#[$($rule:tt)+])* $field:ident: $type:ty,)*)
        { [$first:ident $($word:ident)*] $effect:ident $operation:ident |$at:ident $(, $reply:ident)?|
            $call:expr => $report:ty $(as $kind:ident $({ $($detail:tt)+ })?)? $(: $failures:expr)?, $about:literal }
    ) => {
        #[derive(Debug, serde::Deserialize, schemars::JsonSchema, clap::Args)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        #[schemars(transform = $crate::requests::describe::<Self>)]
        pub struct $operation {
            $($(#[$($before)+])* pub $subject: $subject_type,)*
            $($(#[$($given)+])* pub $part: $part_type,)*
            $($(#[$($rule)+])* pub $field: $type,)*
        }

        impl $crate::requests::Operation for $operation {
            const NAME: &'static str = concat!(stringify!($first) $(, " ", stringify!($word))*);
            const ID: &'static str = concat!(stringify!($first) $(, "-", stringify!($word))*);
            const ABOUT: &'static str = $about;
            const EFFECT: $crate::requests::Effect = $crate::requests::Effect::$effect;
            $(const KIND: $crate::requests::Kind = $crate::requests::Kind::$kind $({ $($detail)+ })?;)?

            type Report<'answer> = $report;
            type Output = $crate::requests::operations!(@output $($kind)?);

            $(fn project(&self) -> $crate::requests::Project {
                let project: fn(&Self) -> $crate::requests::Project = $project;
                project(self)
            })?

            async fn perform(
                self,
                folder: $crate::requests::Folder<'_>,
                reply: &mut dyn $crate::requests::Reply<Self>,
            ) -> Result<Result<$crate::requests::ExitStatus, $crate::Cancel>, $crate::DeploymentError> {
                let Self { $($subject,)* $($part,)* $($field,)* } = self;
                $(let $reply = &mut *reply;)?
                $crate::requests::operations!(@open folder $opens |$at| $crate::requests::operations!(@end reply [$($kind)?] $call => $report $(: $failures)?))
            }
        }
    };
    (@open $folder:ident [] |$at:ident| $answer:expr) => {{
        let $at = $folder;
        $answer
    }};
    (@open $folder:ident [$opens:ident($place:expr)] |$at:ident| $answer:expr) => { $folder.run.$opens($folder.host, $place, async |$at| $answer).await };
    (@output List) => { Vec<Self::Report<'static>> };
    (@output $($kind:ident)?) => { Self::Report<'static> };
    (@end $reply:ident [Process] $call:expr => $report:ty) => { Box::pin($call).await };
    (@end $reply:ident [$kind:ident] $call:expr => $report:ty) => { Box::pin($call).await.map(|()| Ok($crate::requests::ExitStatus::Exited(0))) };
    (@end $reply:ident [] $call:expr => $report:ty $(: $failures:expr)?) => {{
        let $crate::requests::Answer { report, failures } = $crate::requests::Answer::<$report>::from(Box::pin($call).await?);
        let sent = $reply.send(&report);
        let failures = sent.err().into_iter().chain(failures)$(.chain($failures(report)))?;
        $crate::DeploymentError::all(failures).map(|()| Ok($crate::requests::ExitStatus::Exited(0)))
    }};
    ($($first:ident $($word:ident)*: $effect:ident $operation:ident($($place:tt)+) $([$($group:ident $(: $members:ty)? $(= $choice:ty)?),+])? $({ $($fields:tt)* })?
        = |$at:ident $(, $reply:ident)?| $call:expr => $report:ty $(as $kind:ident $({ $($detail:tt)+ })?)? $(: $failures:expr)?, $about:literal;)+
    ) => {
        $($crate::requests::operations! {
            @place ($($place)+) () ($($($fields)*)? $($(#[command(flatten)] $(#[serde(flatten)] $group: $members)? $(#[serde(default)] $group: $choice)?,)+)?) {
                [$first $($word)*] $effect $operation |$at $(, $reply)?| $call => $report $(as $kind $({ $($detail)+ })?)? $(: $failures)?, $about
            }
        })+

        pub(super) fn each(visitor: &mut impl $crate::requests::Visitor) { $(visitor.operation::<$operation>();)+ }
    };
}

pub fn each(visitor: &mut impl Visitor) {
    development::each(visitor);
    machines::each(visitor);
    programs::each(visitor);
    releases::each(visitor);
    environments::each(visitor);
    state::each(visitor);
    databases::each(visitor);
    backups::each(visitor);
    volumes::each(visitor);
    telemetry::each(visitor);
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use answers::Answer;
pub use answers::{CapturedText, Execution, Invocation, Kind, OperationResult, Reply};
pub use arguments::{Assignment, Call, Moment, Place, Request};
pub(crate) use arguments::{choice, describe, exclusive};
pub(crate) use operations;

pub use crate::errors::Interruption;
