use core::fmt::Display;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::Serialize;
use zirbana::declaration::Lookup;
use zirbana::diagnostics::SourceMap;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana_terminal::process::ExitStatus;

use crate::definition::disclosure::Printable;
use crate::definition::target::Target;
use crate::definition::{Definition, EvaluationError};
use crate::errors::Surrounding;
use crate::host::{DefinitionSource, Host, Run};
use crate::operator::{Context, Operator};
use crate::plan::report::PartialPlan;
use crate::{Cancel, DeploymentError};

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
    note = "an operation takes one line in its request module, `state inspect: Read Inspect(environment) = context.inspect(&environment) => Inspection, \"Read stored …\";`"
)]
pub trait Declaration {
    const NAME: &'static str;
    const ID: &'static str;
    const ABOUT: &'static str;
    const EFFECT: Effect;
}

#[expect(async_fn_in_trait, reason = "Callers await an operation on the thread that started it, as its reply borrows their writer")]
pub trait Operation: Declaration + Arguments {
    type Report<'answer>: Serialize + JsonSchema + Display + Printable;
    type Output: JsonSchema;

    const KIND: Kind = Kind::Single;

    async fn perform(self, at: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError>;
}

#[expect(async_fn_in_trait, reason = "Callers await an operation on the thread that started it, as its reply borrows their writer")]
pub trait Unary: Declaration + Arguments {
    type Answer: Answer;

    async fn answer(self, at: At<'_, Self>) -> Result<Self::Answer, DeploymentError>;
}

impl<O: Unary> Operation for O {
    type Report<'answer> = <O::Answer as Answer>::Report;
    type Output = <O::Answer as Answer>::Report;

    async fn perform(self, at: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let answer = self.answer(at).await?.into_partial();
        let sent = reply.send(&answer.report);
        DeploymentError::all(sent.err().into_iter().chain(answer.failures)).map(|()| Ok(ExitStatus::Exited(0)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Read,
    Create,
    Change,
    Replace,
    Run,
}

// --- [PLACES]

pub type At<'at, Input> = <<Input as Arguments>::On as Open>::Opened<'at>;

#[expect(async_fn_in_trait, reason = "What is opened borrows the definition, and work on it stays on the thread that opened it")]
pub impl(crate) trait Open {
    type Opened<'run>;

    fn project(&self) -> Project { Project::Required }

    async fn open<T>(&self, run: &Run, host: &Host, work: impl AsyncFnOnce(Self::Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError>;
}

impl Open for Name {
    type Opened<'run> = &'run Operator<'run>;

    async fn open<T>(&self, run: &Run, host: &Host, work: impl AsyncFnOnce(Self::Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        Definition::load(run, host).await?.operate(run, host, self, async |operator| work(operator).await).await
    }
}

impl Open for Target {
    type Opened<'run> = &'run Context<'run>;

    async fn open<T>(&self, run: &Run, host: &Host, work: impl AsyncFnOnce(Self::Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        Definition::load(run, host).await?.open(run, host, self, async |context| work(context).await).await
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Folder<'run> {
    pub run: &'run Run,
    pub host: &'run Host,
}

#[derive(Debug, Clone, Copy)]
pub enum Project {
    Required,
    Optional,
    Directory,
}

impl Open for Project {
    type Opened<'run> = Folder<'run>;

    fn project(&self) -> Project { *self }

    async fn open<T>(&self, run: &Run, host: &Host, work: impl AsyncFnOnce(Self::Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> { work(Folder { run, host }).await }
}

impl Project {
    async fn resolve(self, directory: &Path, definition: &DefinitionSource) -> Result<PathBuf, DeploymentError> {
        let folder = fs_err::tokio::canonicalize(directory).await.map_err(|source| DeploymentError::from(source).during("resolve the project directory"))?;
        match self {
            Self::Required => definition.root(&folder).await?.ok_or_else(|| EvaluationError::Missing.into()),
            Self::Optional => definition.root(&folder).await.map(|root| root.unwrap_or(folder)),
            Self::Directory => Ok(folder),
        }
    }
}

// --- [VISITORS]

pub trait Visitor {
    fn operation<O: Operation>(&mut self);
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub(crate) fn located(&self, error: DeploymentError) -> DeploymentError {
        let environment = self.environment.map(|environment| environment.id.name());
        let located = match self.positions {
            Some(positions) => locate(error, self.document, positions, environment),
            None => error,
        };
        located.within(environment.map(|name| Surrounding::of(self.document, name)))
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
        let opening = async |run: &Run| {
            let operator = self.context(run, host).operator(environment)?;
            work(&operator).await.map_err(|error| operator.located(error))
        };
        run.within(self.document().timeout).connected(opening).await
    }
}

fn locate(error: DeploymentError, document: &Document, positions: &SourceMap, within: Option<&Name>) -> DeploymentError {
    error.map_leaves(within, &|leaf, within| match leaf.into_source::<PartialPlan>() {
        Ok(PartialPlan(mut plan)) => {
            plan.map_failures(|failure, environment| locate(failure, document, positions, Some(environment)));
            PartialPlan(plan).into()
        }
        Err(DeploymentError::Refused { refusals, environment }) => {
            let environment = environment.as_ref().or(within).and_then(|name| document.environments.find(name));
            EvaluationError::Refused(positions.locate(document, environment, refusals)).into()
        }
        Err(leaf) => leaf,
    })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! operations {
    (@answer [$($operation:tt)+] ($($field:ident),*) = $at:ident.$method:ident($($value:expr),*) => $answer:ty) => {
        impl $crate::requests::Unary for $($operation)+ {
            type Answer = $answer;

            async fn answer(self, $at: $crate::requests::At<'_, Self>) -> Result<$answer, $crate::DeploymentError> {
                $(let $field = self.$field;)*
                Box::pin($at.$method($($value),*)).await.map(Into::into)
            }
        }
    };
    (@answer [$($operation:tt)+]) => {};
    ($($first:ident $($word:ident)*: $effect:ident $operation:ident $(<{ $variant:path }>)? $(<$call:ident>)?
       $(($($field:ident),*) = $at:ident.$called:ident($($value:expr),*) => $report:ty)? $(= $method:path => $answer:ty)?, $about:literal;)+) => {
        $($crate::requests::operations! { @answer [$operation $(<{ $variant }>)? $(<$call>)?] $(($($field),*) = $at.$called($($value),*) => $report)? })+

        $(impl $crate::requests::Declaration for $operation $(<{ $variant }>)? $(<$call>)? {
            const NAME: &'static str = concat!(stringify!($first) $(, " ", stringify!($word))*);
            const ID: &'static str = concat!(stringify!($first) $(, "-", stringify!($word))*);
            const ABOUT: &'static str = $about;
            const EFFECT: $crate::requests::Effect = $crate::requests::Effect::$effect;
        })+

        $($(
            #[$crate::requests::request(environment)]
            pub struct $operation {}

            impl $crate::requests::Unary for $operation {
                type Answer = $answer;

                async fn answer(self, operator: $crate::requests::At<'_, Self>) -> Result<$answer, $crate::DeploymentError> { Box::pin($method(operator)).await.map(Into::into) }
            }
        )?)+

        pub(super) fn each(visitor: &mut impl $crate::requests::Visitor) { $(visitor.operation::<$operation $(<{ $variant }>)? $(<$call>)?>();)+ }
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

pub use answers::{Answer, CapturedStream, CapturedText, Execution, Interruption, Invocation, Kind, OperationResult, Partial, Reply, Surface};
pub use arguments::{Arguments, Assignment, Call, Moment, Place, Request};
pub(crate) use arguments::{decoded, request};
pub(crate) use operations;
