use core::num::NonZero;
use core::{fmt, iter};
use std::path::PathBuf;

use clap::ValueHint;
use itertools::Either;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference};

use super::{Folder, Open, choice, operations};
use crate::definition::Definition;
use crate::definition::target::{Apps, Target};
use crate::host::{Host, Run, boxed};
use crate::plan::{self, Intended, ReleaseRequest, report};
use crate::releases::delivery::{self, preview};
use crate::releases::redeployment::Resumed;
use crate::releases::reviews::{ApplyReport, Payload, Rendered, Reviewable, Reviewed, SavedFile};
use crate::releases::rollouts::Status;
use crate::releases::runs::{Action, RunReport, Submission};
use crate::retirement::report::Outcome;
use crate::retirement::{Applied, Retirement};
use crate::{Context, DeploymentError, Operator, RemovalSelection};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REVIEWS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(from = "Option<PathBuf>")]
#[schemars(with = "Option<PathBuf>")]
pub enum Review {
    #[default]
    Show,
    Save(PathBuf),
    Apply,
}

choice! {
    Review {
        Apply { #[arg(long, help = "Apply the plan")] apply: bool } => Self::Apply,
        Save { #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")] out: Option<PathBuf> } => out.into(),
    }
}

impl From<Option<PathBuf>> for Review {
    fn from(out: Option<PathBuf>) -> Self { out.map_or(Self::Show, Self::Save) }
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
    pub(super) async fn answer<Planned: Reviewable, Planning: Future<Output = Result<Planned, DeploymentError>>>(
        self,
        plan: impl FnOnce() -> Planning,
    ) -> Result<(Reviewed<Planned::Report>, Vec<DeploymentError>), DeploymentError> {
        let Self { operator, review } = self;
        let planned = boxed(plan).await?;
        let shown = Reviewed::Plan(planned.rendered()?);
        let (open, payload) = planned.into_payload();
        Ok(match (review, payload) {
            (Review::Show, _) => (shown, open.into_iter().collect()),
            (Review::Save(_) | Review::Apply, Err(refused)) => (shown, vec![open.unwrap_or(refused)]),
            (Review::Save(path), Ok(payload)) => (shown, iter::chain(SavedFile::write(payload, operator, path).await.err(), open).collect()),
            (Review::Apply, Ok(payload)) => {
                let (recorded, failure) = Box::pin(operator.submit(payload, None, Submission::Follow)).await?;
                (Reviewed::Recorded(recorded), failure.into_iter().collect())
            }
        })
    }

    async fn propose<'plan, Intending: Future<Output = Result<Intended<'plan>, DeploymentError>>>(
        self,
        intend: impl FnOnce() -> Intending,
    ) -> Result<(Reviewed<report::Plan>, Vec<DeploymentError>), DeploymentError> {
        let proposing = async |review: plan::Review<'_>| {
            let intended = boxed(intend).await?;
            self.answer(|| self.plan(&intended, review)).await
        };
        match self.review {
            Review::Show => Box::pin(proposing(plan::Review::default())).await,
            Review::Apply => Box::pin(proposing(plan::Review::saving())).await,
            Review::Save(_) => self.keeping_images(async || proposing(plan::Review::saving()).await).await,
        }
    }
}

// --- [RELEASES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "ReleaseArguments")]
#[schemars(with = "ReleaseArguments")]
pub enum Release {
    Definition { environment: Target, apps: Apps },
    Plan(PathBuf),
}

choice! { Release { Stated { #[command(flatten)] arguments: ReleaseArguments } => Self::try_from(arguments)? } }

#[derive(Deserialize, JsonSchema, clap::Args)]
struct ReleaseArguments {
    #[arg(help = "The environment. Defaults to local")]
    environment: Option<Target>,
    #[arg(value_name = "APP", help = "Change these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
    apps: Vec<Id<{ Kind::App }>>,
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, conflicts_with_all = ["environment", "apps"])]
    #[arg(help = "Apply a plan saved with `--out`. The file selects the environment and resources")]
    plan: Option<PathBuf>,
}

impl TryFrom<ReleaseArguments> for Release {
    type Error = DeploymentError;

    fn try_from(ReleaseArguments { environment, apps, plan }: ReleaseArguments) -> Result<Self, DeploymentError> {
        match plan {
            None => Ok(Self::Definition { environment: environment.unwrap_or_default(), apps: apps.into_iter().collect() }),
            Some(plan) if environment.is_none() && apps.is_empty() => Ok(Self::Plan(plan)),
            Some(_) => Err(DeploymentError::refused("plan", "selects its environment and apps by itself. Leave out `environment` and `apps`")),
        }
    }
}

choice! {
    Submission {
        Detach { #[arg(long, help = "Return the run identity immediately while the release continues")] detach: bool } => Self::Detach,
        Handoff { #[arg(long, help = "Leave the release for the environment's controller and return its run identity")] handoff: bool } => Self::Handoff,
        Follow {} => Self::Follow,
    }
}

choice! {
    RemovalSelection {
        Workloads { #[arg(long, help = "Select all workloads instead of obsolete resources")] workloads: bool } => Self::Workloads,
        Obsolete {
            #[arg(long, value_name = "RESOURCE", help = "Select retained data or a failed order by its full address in the plan (volume:data or machine:web/order:<uuid>)")]
            delete: Vec<Address>,
        } => Self::Obsolete { delete: delete.into_iter().collect() },
    }
}

// --- [REPORTS]

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Removed {
    pub environment: Name,
    pub preview: Name,
    pub found: bool,
    pub pending: bool,
    pub outcomes: Vec<Outcome>,
}

impl fmt::Display for Removed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match (self.found, self.pending) {
            (false, _) => "is absent",
            (true, true) => "partly removed",
            (true, false) => "removed",
        };
        writeln!(out, "{} of {} {state}", self.preview, self.environment)?;
        self.outcomes.iter().try_for_each(|outcome| writeln!(out, "  {outcome}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Folder<'_> {
    async fn plan(self, target: Target, apps: Apps, out: Option<PathBuf>) -> Result<(Reviewed<report::Plan>, Vec<DeploymentError>), DeploymentError> {
        let Self { run, host } = self;
        let Some(environment) = target.selecting(&apps)? else {
            out.is_none().ok_or_else(|| DeploymentError::refused(LOCAL, "local plans run from their own checkout. Save the plan of a named environment"))?;
            let planning = async |context: &Context<'_>| {
                let plan = Box::pin(context.plan_checkout()).await?;
                Ok::<_, DeploymentError>((Reviewed::Plan(Rendered::new(&plan)?), plan.resolved().err().into_iter().collect()))
            };
            return Definition::load(run, host).await?.open(run, host, &Target::Local, planning).await;
        };
        let place = (environment.clone(), Review::from(out));
        place.open(run, host, async |reviewer: Reviewer<'_>| reviewer.propose(|| reviewer.intended(&apps)).await).await
    }

    async fn apply(self, release: Release, parallel: Option<NonZero<usize>>, submission: Submission) -> Result<(Rendered<ApplyReport>, Option<DeploymentError>), DeploymentError> {
        let Self { run, host } = self;
        let (target, release) = match release {
            Release::Definition { environment, apps } => (environment, Either::Left(ReleaseRequest { apps, ..ReleaseRequest::default() })),
            Release::Plan(path) => {
                let bytes = run.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
                let saved = zirbana::decoding::read::<SavedFile>(&bytes)?;
                (Target::Named(saved.environment().clone()), Either::Right(saved))
            }
        };
        let applying = async |context: &Context<'_>| {
            let payload = match release {
                Either::Left(request) => Payload::Deploy(Box::new(request)),
                Either::Right(saved) => Payload::Saved(saved.open(context).await?),
            };
            Box::pin(context.submit(payload, parallel, submission)).await
        };
        Definition::load(run, host).await?.open(run, host, &target, applying).await
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    plan: Change Plan(Project::Required) {
        #[arg(default_value = LOCAL, help = "The environment, such as production")]
        environment: Target,
        #[arg(value_name = "APP", help = "Plan these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
        apps: Vec<Id<{ Kind::App }>>,
        #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
        out: Option<PathBuf>,
    } = |folder| folder.plan(environment, apps.into_iter().collect(), out) => Reviewed<report::Plan>,
        "Show placement, observed resources and proposed changes without applying them";

    apply: Replace Apply(Project::Required)[release: Release] {
        #[arg(long, help = "Maximum concurrent operations of a deployment. Defaults to the controller's available processors")]
        parallel: Option<NonZero<usize>>,
        #[command(flatten)]
        #[serde(default)]
        submission: Submission,
    } = |folder| folder.apply(release, parallel, submission) => Rendered<ApplyReport>, "Apply the definition or a saved plan locally or on the environment's machines";

    rollback: Change Rollback(review) {
        #[arg(long, value_name = "UUID", help = "Restore this release, or this release of one app, instead of the one before the current")]
        to: Option<Uuid>,
    } = |reviewer| reviewer.propose(|| reviewer.rollback(to)) => Reviewed<report::Plan>, "Plan the return to an earlier release of the apps, or restore it";

    promote: Change Promote(subject, review as to, "The environment that gets them, such as `production`") {
        #[arg(help = "The environment that runs the tested releases, such as `staging`")]
        from: Name,
        #[arg(value_name = "APP", help = "Change these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
        apps: Vec<Id<{ Kind::App }>>,
    } = |reviewer| reviewer.propose(async || reviewer.promotion(&from, &apps.into_iter().collect()).await) => Reviewed<report::Plan>,
        "Plan the releases one environment tested for another one, with the same images, or apply them";

    repeat: Change Repeat(subject, review) {
        #[arg(help = "The task's address, such as app:shop/process:migrate")]
        task: ProcessReference,
    } = |reviewer| reviewer.answer(|| reviewer.repetition(task)) => Reviewed<Repetition>, "Show the last run of a task that failed or was lost, or run it again with the release of its app";

    destroy: Change Destroy(review) {
        #[command(flatten)]
        #[serde(default)]
        selection: RemovalSelection,
    } = |reviewer| reviewer.answer(|| reviewer.retirement(selection)) => Reviewed<Retirement>, "Plan the removal of what an environment holds, or remove it";

    release status: Read ReleaseStatus(environment) {
        #[arg(value_name = "APP", help = "Show these apps alone, such as `app:shop`. Defaults to every app")]
        apps: Vec<Id<{ Kind::App }>>,
    } = |operator| operator.release_status(&apps.into_iter().collect()) => Status, "Show which release each app and host runs, and how far a new version is";

    release continue: Change ContinueRelease(environment) {
        #[arg(help = "The app whose new version takes its next step, such as `app:shop`")]
        app: Id<{ Kind::App }>,
    } = |operator| operator.continue_release(&app) => Status, "Pass the step that a new version waits at, or go on without waiting for its comparison";

    release abort: Change AbortRelease(environment) {
        #[arg(help = "The app that returns to its former version, such as `app:shop`")]
        app: Id<{ Kind::App }>,
        #[arg(long, help = "Why, as the record of the release will say it")]
        reason: Option<String>,
    } = |operator| operator.abort_release(&app, reason.unwrap_or_else(|| "a person took it back".to_owned())) => Status,
        "Return an app to its former version while a new one takes over";

    release resume: Change ResumeDelivery(environment) = |operator| operator.resume_delivery() => Resumed, "Allow delivery to release again after a rollback";

    run follow: Read FollowRun(subject, target) {
        #[arg(help = "The run identity")]
        id: Uuid,
        #[arg(long, help = "Show the changes after this event number. Starts at the beginning by default")]
        after: Option<u64>,
    } = |context| context.control_run(id, Action::Follow, after) => RunReport, "Follow a retained operation from its saved position";

    run resume: Run ResumeRun(subject, target) {
        #[arg(help = "The run identity")]
        id: Uuid,
        #[arg(long, help = "Include the changes after this event number")]
        after: Option<u64>,
    } = |context| context.control_run(id, Action::Resume, after) => RunReport, "Continue an interrupted operation";

    run cancel: Change CancelRun(subject, target) {
        #[arg(help = "The run identity")]
        id: Uuid,
        #[arg(long, help = "Include the changes after this event number")]
        after: Option<u64>,
    } = |context| context.control_run(id, Action::Cancel, after) => RunReport, "Ask a worker to stop and report its current state";

    delivery: Replace Delivery(Project::Optional)[settings: delivery::Settings] {
        #[command(subcommand)]
        action: Option<delivery::Action>,
    } = |folder, reply| folder.run.connected(async |run| Box::pin(delivery::deliver(run, folder.host, settings, action, &mut |report| reply.send(report))).await) => delivery::Report as List,
        "Deliver an exact GitHub revision and reconcile preview lifetimes";

    preview list: Read Previews(environment, "The production environment whose previews to list") = |operator| operator.previews() => preview::Listed, "List the environment's preview releases";

    preview remove: Replace RemovePreview(environment, "The production environment whose preview to remove") {
        #[arg(help = "The preview name shown by `preview list`")]
        preview: Name,
    } = |operator| async {
        let removed = operator.remove_preview(&preview).await?;
        let (found, pending) = (removed.is_some(), removed.as_ref().is_some_and(Applied::is_partial));
        let (outcomes, unresolved) = removed.map_or_default(Applied::into_parts);
        Ok::<_, DeploymentError>((Removed { environment: operator.name().clone(), preview, found, pending, outcomes }, unresolved))
    } => Removed, "Remove a named preview and its resources";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::application::task::Repetition;
