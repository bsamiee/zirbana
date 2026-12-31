use core::fmt;
use core::num::NonZero;
use core::pin::Pin;
use std::path::PathBuf;

use clap::ValueHint;
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference};
use zirbana_terminal::process::ExitStatus;

use super::{At, Folder, Open, Operation, Partial, Reply, Unary, decoded, operations, request};
use crate::definition::Definition;
use crate::definition::target::{Apps, Target};
use crate::errors::unsupported_by;
use crate::host::{Host, Run, boxed};
use crate::plan::{self, report};
use crate::releases::delivery;
use crate::releases::redeployment::VersionPlan;
use crate::releases::reviews::{ApplyReport, Rendered, Reviewable, Reviewed, SavedFile};
use crate::releases::runs::{Payload, Submission};
use crate::retirement::{Retirement, Selection};
use crate::state::work::Disclosed;
use crate::{Cancel, Context, DeploymentError, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEWS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "ReviewArguments")]
#[schemars(with = "ReviewArguments")]
pub enum Review {
    #[default]
    Show,
    Save(PathBuf),
    Apply,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
struct ReviewArguments {
    #[arg(long, help = "Apply the plan")]
    #[serde(skip)]
    apply: bool,
    #[arg(long, conflicts_with = "apply", value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    out: Option<PathBuf>,
}

decoded! { ReviewArguments => Review }

impl TryFrom<ReviewArguments> for Review {
    type Error = DeploymentError;

    fn try_from(ReviewArguments { apply, out }: ReviewArguments) -> Result<Self, DeploymentError> {
        match (apply, out) {
            (false, None) => Ok(Self::Show),
            (false, Some(path)) => Ok(Self::Save(path)),
            (true, None) => Ok(Self::Apply),
            (true, Some(_)) => Err(DeploymentError::Destination { name: "out".to_owned(), reason: "choose whether to apply the plan or save it for review".to_owned() }),
        }
    }
}

impl Open for (Name, Review) {
    type Opened<'run> = Reviewer<'run>;

    async fn open<T>(&self, run: &Run, host: &Host, work: impl AsyncFnOnce(Self::Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (environment, review) = self;
        if let Review::Save(path) = review {
            SavedFile::require_vacant(host, path).await?;
        }
        environment.open(run, host, async |operator| work(Reviewer { operator, review }).await).await
    }
}

#[derive(Clone, Copy, derive_more::Deref)]
pub struct Reviewer<'run> {
    #[deref(forward)]
    operator: &'run Operator<'run>,
    review: &'run Review,
}

impl fmt::Debug for Reviewer<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Reviewer").field("review", self.review).finish_non_exhaustive() }
}

impl Reviewer<'_> {
    pub(super) async fn answer<Planned: Reviewable>(self, planning: Pin<Box<impl Future<Output = Result<Planned, DeploymentError>>>>) -> Result<Partial<Reviewed<Planned::Report>>, DeploymentError> {
        let Self { operator, review } = self;
        let reviewing = async || {
            let planned = planning.await?;
            let shown = Reviewed::Plan(planned.rendered()?);
            let (open, saved) = planned.into_saved();
            Ok::<_, DeploymentError>(match (review, saved) {
                (Review::Show, _) => Partial::new(shown, open),
                (Review::Save(_) | Review::Apply, Err(refused)) => Partial::new(shown, [open.unwrap_or(refused)]),
                (Review::Save(path), Ok(saved)) => Partial::new(shown, SavedFile::write(saved, operator, path).await.err().into_iter().chain(open)),
                (Review::Apply, Ok(saved)) => {
                    let (recorded, failure) = Box::pin(operator.submit(Payload::Saved(saved), None, Submission::Follow)).await?;
                    Partial::new(Reviewed::Recorded(recorded), failure)
                }
            })
        };
        if Planned::KEEPS_IMAGES && matches!(review, Review::Save(_)) { operator.keeping_images(reviewing).await } else { Box::pin(reviewing()).await }
    }
}

// --- [DEPLOYMENTS]

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct Selected {
    #[arg(value_name = "APP", help = "Change these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
    #[serde(default)]
    pub apps: Vec<Id<{ Kind::App }>>,
}

#[request(Project::Required)]
pub struct Plan {
    #[arg(default_value = LOCAL, help = "The environment, such as production")]
    #[serde(default)]
    pub environment: Target,
    #[command(flatten)]
    #[serde(flatten)]
    pub selected: Selected,
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    pub out: Option<PathBuf>,
}

impl Unary for Plan {
    type Answer = Partial<Reviewed<report::Plan>>;

    async fn answer(self, Folder { run, host }: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let apps = self.selected.apps.into_iter().collect::<Apps>();
        let review = self.out.map_or(Review::Show, Review::Save);
        let Some(environment) = self.environment.selecting(&apps)? else {
            (review == Review::Show).ok_or_else(|| unsupported_by(&literal!(Name, LOCAL), "local plans run from their own checkout. Save the plan of a named environment"))?;
            let planning = async |context: &Context<'_>| {
                let plan = Box::pin(context.plan_checkout()).await?;
                Ok::<_, DeploymentError>(Partial::new(Reviewed::Plan(Rendered::new(&plan)?), plan.resolved().err()))
            };
            return Definition::load(run, host).await?.open(run, host, &Target::Local, planning).await;
        };
        let place = (environment.clone(), review);
        let planning = async |reviewer: Reviewer<'_>| {
            let intended = reviewer.intended().await?;
            let review = plan::Review::from(&apps);
            let review = if *reviewer.review == Review::Show { review } else { review.saving() };
            reviewer.answer(boxed(|| reviewer.plan(&intended, review))).await
        };
        place.open(run, host, planning).await
    }
}

#[request(Project::Required)]
pub struct Apply {
    #[arg(help = "The environment. Defaults to local")]
    pub environment: Option<Target>,
    #[command(flatten)]
    #[serde(flatten)]
    pub selected: Selected,
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath)]
    #[arg(help = "Apply a plan saved with `--out`. The file selects the environment and resources")]
    pub plan: Option<PathBuf>,
    #[arg(long, help = "Maximum concurrent operations of a deployment. Defaults to the controller's available processors")]
    pub parallel: Option<NonZero<usize>>,
    #[arg(long, help = "Return the run identity immediately while the release continues")]
    #[serde(default)]
    pub detach: bool,
    #[arg(long, help = "Leave the release for the environment's controller and return its run identity")]
    #[serde(default)]
    pub handoff: bool,
}

impl Unary for Apply {
    type Answer = Partial<Rendered<ApplyReport>>;

    async fn answer(self, Folder { run, host }: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let Self { environment, selected, plan, parallel, detach, handoff } = self;
        let saved = match plan {
            None => None,
            Some(path) if environment.is_none() && selected.apps.is_empty() => {
                let bytes = run.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
                Some(zirbana::decoding::read::<SavedFile>(&bytes)?)
            }
            Some(_) => return Err(DeploymentError::Destination { name: "plan".to_owned(), reason: "the saved plan already names its environment and apps".to_owned() }),
        };
        let target = saved.as_ref().map_or_else(|| environment.unwrap_or_default(), |contents| Target::Named(contents.environment().clone()));
        let submission = match (handoff, detach) {
            (true, _) => Submission::Handoff,
            (false, true) => Submission::Detach,
            (false, false) => Submission::Follow,
        };
        let applying = async |context: &Context<'_>| {
            let payload = match saved {
                Some(contents) => Payload::Saved(contents.open(context).await?),
                None => Payload::Deploy(selected.apps.into_iter().collect()),
            };
            Box::pin(context.submit(payload, parallel, submission)).await.map(Partial::from)
        };
        Definition::load(run, host).await?.open(run, host, &target, applying).await
    }
}

#[request(review)]
pub struct Rollback {
    #[arg(long, value_name = "UUID", help = "Restore this release, or this release of one app, instead of the one before the current")]
    pub to: Option<Uuid>,
}

#[request(subject, review)]
pub struct Repeat {
    #[arg(help = "The task's address, such as app:shop/process:migrate")]
    pub task: ProcessReference,
}

#[request(review)]
pub struct Destroy {
    #[arg(long, conflicts_with = "delete", help = "Select all workloads instead of obsolete resources")]
    #[serde(default)]
    pub workloads: bool,
    #[arg(long, value_name = "RESOURCE", help = "Select retained data or a failed order by its full address in the plan (volume:data or machine:web/order:<uuid>)")]
    #[serde(default)]
    pub delete: Vec<Address>,
}

impl Unary for Destroy {
    type Answer = Partial<Reviewed<Retirement<Disclosed>>>;

    async fn answer(self, reviewer: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let Self { environment, workloads, delete, .. } = self;
        let selection = match (workloads, delete.as_slice()) {
            (false, _) => Selection::Obsolete { data: delete.into_iter().collect() },
            (true, []) => Selection::Workloads,
            (true, [_, ..]) => return Err(DeploymentError::Destination { name: environment.to_string(), reason: "choose all workloads or name obsolete data to delete".to_owned() }),
        };
        reviewer.answer(boxed(|| reviewer.retirement(selection))).await
    }
}

// --- [DELIVERY]

#[request(Project::Optional)]
pub struct Delivery {
    #[command(subcommand)]
    pub action: Option<delivery::Action>,
    #[command(flatten)]
    #[serde(flatten)]
    pub settings: delivery::Settings,
}

impl Operation for Delivery {
    type Report<'answer> = delivery::Report;
    type Output = Vec<delivery::Report>;

    const KIND: super::Kind = super::Kind::List;

    async fn perform(self, Folder { run, host }: At<'_, Self>, reply: &mut dyn Reply<Self>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Self { action, settings } = self;
        run.connected(async |run| Box::pin(delivery::deliver(run, host, settings, action, &mut |report| reply.send(report))).await).await.map(|()| Ok(ExitStatus::Exited(0)))
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    plan: Change Plan, "Show placement, observed resources and proposed changes without applying them";
    apply: Replace Apply, "Apply the definition or a saved plan locally or on the environment's machines";
    rollback: Change Rollback(to) = reviewer.answer(boxed(|| reviewer.rollback(to))) => Partial<Reviewed<VersionPlan>>, "Plan the return to an earlier release of the apps, or restore it";
    repeat: Change Repeat(task) = reviewer.answer(boxed(|| reviewer.repetition(task))) => Partial<Reviewed<Repetition>>,
        "Show the last run of a task that failed or was lost, or run it again with the release of its app";
    destroy: Change Destroy, "Plan the removal of what an environment holds, or remove it";
    delivery: Replace Delivery, "Deliver an exact GitHub revision and reconcile preview lifetimes";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::application::task::Repetition;
