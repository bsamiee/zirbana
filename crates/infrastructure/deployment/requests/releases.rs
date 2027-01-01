use core::iter;
use core::num::NonZero;
use std::path::PathBuf;

use clap::ValueHint;
use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference};

use super::{Folder, choice, operations};
use crate::definition::target::{Apps, Target};
use crate::host::boxed;
use crate::plan::{self, Intended, ReleaseRequest, report};
use crate::releases::delivery::{self, preview};
use crate::releases::redeployment::Resumed;
use crate::releases::reviews::{ApplyReport, Payload, Rendered, Reviewable, Reviewed, SavedFile};
use crate::releases::rollouts::{Decision, Status};
use crate::releases::runs::{Action, RunReport, Submission};
use crate::retirement::Retirement;
use crate::{Context, DeploymentError, Operator, RemovalSelection};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct PlanFile {
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(from = "PlanFile")]
#[schemars(with = "PlanFile")]
pub enum Review {
    Show,
    Save(PathBuf),
    Apply,
}

choice! {
    Review {
        Apply { #[arg(long, help = "Apply the plan")] apply: bool } => Self::Apply,
        Save { #[command(flatten)] file: PlanFile } => file.into(),
    }
}

impl From<PlanFile> for Review {
    fn from(PlanFile { out }: PlanFile) -> Self { out.map_or(Self::Show, Self::Save) }
}

impl Review {
    pub(super) async fn answer<Planned: Reviewable, Planning: Future<Output = Result<Planned, DeploymentError>>>(
        &self,
        operator: &Operator<'_>,
        plan: impl FnOnce() -> Planning,
    ) -> Result<(Reviewed<Planned::Report>, Vec<DeploymentError>), DeploymentError> {
        if let Self::Save(path) = self {
            SavedFile::require_vacant(operator.host, path).await?;
        }
        let planned = boxed(plan).await?;
        let shown = Reviewed::Plan(planned.rendered()?);
        let (open, payload) = planned.into_payload();
        Ok(match (self, payload) {
            (Self::Show, _) => (shown, open.into_iter().collect()),
            (Self::Save(_) | Self::Apply, Err(refused)) => (shown, vec![open.unwrap_or(refused)]),
            (Self::Save(path), Ok(payload)) => (shown, iter::chain(SavedFile::write(payload, operator, path).await.err(), open).collect()),
            (Self::Apply, Ok(payload)) => {
                let (recorded, failure) = Box::pin(operator.submit(payload, None, Submission::Follow)).await?;
                (Reviewed::Recorded(recorded), failure.into_iter().collect())
            }
        })
    }

    async fn propose<'plan, Intending: Future<Output = Result<Intended<'plan>, DeploymentError>>>(
        &self,
        operator: &Operator<'_>,
        intend: impl FnOnce() -> Intending,
    ) -> Result<(Reviewed<report::Plan>, Vec<DeploymentError>), DeploymentError> {
        let proposing = async |review: plan::Review<'_>| {
            let intended = boxed(intend).await?;
            self.answer(operator, || operator.plan(&intended, review)).await
        };
        match self {
            Self::Show => Box::pin(proposing(plan::Review::default())).await,
            Self::Apply => Box::pin(proposing(plan::Review::saving())).await,
            Self::Save(_) => operator.keeping_images(async || proposing(plan::Review::saving()).await).await,
        }
    }
}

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

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
pub struct SelectedRun {
    #[arg(help = "The run identity")]
    pub id: Uuid,
    #[arg(long, help = "Show the changes after this event number. Starts at the beginning by default")]
    pub after: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

impl Folder<'_> {
    async fn plan(self, target: Target, apps: Apps, file: PlanFile) -> Result<(Reviewed<report::Plan>, Vec<DeploymentError>), DeploymentError> {
        let Self { run, host } = self;
        let Some(environment) = target.selecting(&apps)? else {
            file.out.is_none().ok_or_else(|| DeploymentError::refused(LOCAL, "local plans run from their own checkout. Save the plan of a named environment"))?;
            let planning = async |context: &Context<'_>| {
                let plan = Box::pin(context.plan_checkout()).await?;
                Ok::<_, DeploymentError>((Reviewed::Plan(Rendered::new(&plan)?), plan.resolved().err().into_iter().collect()))
            };
            return run.open(host, &Target::Local, planning).await;
        };
        let review = Review::from(file);
        run.operate(host, environment, async |operator| review.propose(operator, || operator.intended(&apps)).await).await
    }

    async fn apply(self, release: Release, parallel: Option<NonZero<usize>>, submission: Submission) -> Result<(Rendered<ApplyReport>, Option<DeploymentError>), DeploymentError> {
        let Self { run, host } = self;
        match release {
            Release::Definition { environment, apps } => {
                let request = Payload::Deploy(Box::new(ReleaseRequest { apps, ..ReleaseRequest::default() }));
                run.open(host, &environment, async |context| Box::pin(context.submit(request, parallel, submission)).await).await
            }
            Release::Plan(path) => {
                let bytes = run.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
                let saved = zirbana::decoding::read::<SavedFile>(&bytes)?;
                let environment = Target::Named(saved.environment.clone());
                run.open(host, &environment, async |context| Box::pin(context.submit(Payload::Saved(saved.open(context).await?), parallel, submission)).await).await
            }
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    plan: Change Plan(Project::Required)[file: PlanFile] {
        #[arg(default_value = LOCAL, help = "The environment, such as production")]
        environment: Target,
        #[arg(value_name = "APP", help = "Plan these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
        apps: Vec<Id<{ Kind::App }>>,
    } = |folder| folder.plan(environment, apps.into_iter().collect(), file) => Reviewed<report::Plan>,
        "Show placement, observed resources and proposed changes without applying them";

    apply: Replace Apply(Project::Required)[release: Release, submission = Submission] {
        #[arg(long, help = "Maximum concurrent operations of a deployment. Defaults to the controller's available processors")]
        parallel: Option<NonZero<usize>>,
    } = |folder| folder.apply(release, parallel, submission) => Rendered<ApplyReport>, "Apply the definition or a saved plan locally or on the environment's machines";

    rollback: Change Rollback(environment)[review: Review] {
        #[arg(long, value_name = "UUID", help = "Restore this release, or this release of one app, instead of the one before the current")]
        to: Option<Uuid>,
    } = |operator| review.propose(operator, || operator.rollback(to)) => Reviewed<report::Plan>, "Plan the return to an earlier release of the apps, or restore it";

    promote: Change Promote(subject, environment, "The environment that gets them, such as `production`")[review: Review] {
        #[arg(help = "The environment that runs the tested releases, such as `staging`")]
        from: Name,
        #[arg(value_name = "APP", help = "Change these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
        apps: Vec<Id<{ Kind::App }>>,
    } = |operator| review.propose(operator, async || operator.promotion(&from, &apps.into_iter().collect()).await) => Reviewed<report::Plan>,
        "Plan the releases one environment tested for another one, with the same images, or apply them";

    repeat: Change Repeat(subject, environment)[review: Review] {
        #[arg(help = "The task's address, such as app:shop/process:migrate")]
        task: ProcessReference,
    } = |operator| review.answer(operator, || operator.repetition(task)) => Reviewed<Repetition>, "Show the last run of a task that failed or was lost, or run it again with the release of its app";

    destroy: Change Destroy(environment)[selection = RemovalSelection, review: Review] = |operator| review.answer(operator, || operator.retirement(selection)) => Reviewed<Retirement>,
        "Plan the removal of what an environment holds, or remove it";

    release status: Read ReleaseStatus(environment) {
        #[arg(value_name = "APP", help = "Show these apps alone, such as `app:shop`. Defaults to every app")]
        apps: Vec<Id<{ Kind::App }>>,
    } = |operator| operator.release_status(&apps.into_iter().collect()) => Status, "Show which release each app and host runs, and how far a new version is";

    release continue: Change ContinueRelease(environment) {
        #[arg(help = "The app whose new version takes its next step, such as `app:shop`")]
        app: Id<{ Kind::App }>,
    } = |operator| operator.decide_release(&app, Decision::Continue) => Status, "Pass the step that a new version waits at, or go on without waiting for its comparison";

    release abort: Change AbortRelease(environment) {
        #[arg(help = "The app that returns to its former version, such as `app:shop`")]
        app: Id<{ Kind::App }>,
        #[arg(long, default_value = "a person took it back", help = "Why, as the record of the release will say it")]
        reason: String,
    } = |operator| operator.decide_release(&app, Decision::Abort(reason)) => Status, "Return an app to its former version while a new one takes over";

    release resume: Change ResumeDelivery(environment) = |operator| operator.resume_delivery() => Resumed, "Allow delivery to release again after a rollback";

    run follow: Read FollowRun(run: SelectedRun, target) = |context| context.control_run(run.id, Action::Follow, run.after) => RunReport, "Follow a retained operation from its saved position";

    run resume: Run ResumeRun(run: SelectedRun, target) = |context| context.control_run(run.id, Action::Resume, run.after) => RunReport, "Continue an interrupted operation";

    run cancel: Change CancelRun(run: SelectedRun, target) = |context| context.control_run(run.id, Action::Cancel, run.after) => RunReport, "Ask a worker to stop and report its current state";

    delivery: Replace Delivery(Project::Optional)[settings: delivery::Settings] {
        #[command(subcommand)]
        action: Option<delivery::Action>,
    } = |folder, reply| folder.run.connected(async |run| Box::pin(delivery::deliver(run, folder.host, settings, action, &mut |report| reply.send(report))).await) => delivery::Report as List,
        "Deliver an exact GitHub revision and reconcile preview lifetimes";

    preview list: Read Previews(environment, "The production environment whose previews to list") = |operator| operator.previews() => preview::Listed, "List the environment's preview releases";

    preview remove: Replace RemovePreview(environment, "The production environment whose preview to remove") {
        #[arg(help = "The preview name shown by `preview list`")]
        preview: Name,
    } = |operator| operator.remove_preview(preview) => preview::Removed: preview::Removed::into_failures, "Remove a named preview and its resources";
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use crate::application::task::Repetition;
