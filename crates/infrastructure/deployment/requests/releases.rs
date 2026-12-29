use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use clap::ValueHint;
use futures::future::OptionFuture;
use itertools::Either;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::base64::Base64;
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference};
use zirbana_object_storage::RestoreConditions;

use super::{Reply, Request, declared, defined_in, report_variants};
use crate::DeploymentError;
pub use crate::application::task::Repetition;
use crate::application::task::repetition;
use crate::continuity::loading::Change;
use crate::continuity::recovery;
use crate::continuity::recovery::former::{self, Forgotten};
use crate::continuity::removal;
use crate::continuity::restoration::{self, Restoration};
use crate::definition::disclosure::Kept;
use crate::definition::target::{self, Target};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::{Executable, report, seal, unseal};
use crate::releases::{Applied, delivery, rollback, runs};
use crate::retirement::{self, Retirement, Selection};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct Selected {
    #[arg(value_name = "APP", help = "Change these apps alone, with what they need, such as `app:shop`. Defaults to every app")]
    #[serde(default)]
    pub apps: Vec<Id<{ Kind::App }>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[command(flatten)]
    #[serde(flatten)]
    pub selected: Selected,
    #[arg(long, value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    pub out: Option<PathBuf>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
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
    #[arg(long, conflicts_with_all = ["apps", "plan"], help = "Replace this supplier-deleted machine and prepare its archived data for restore")]
    pub recover_machine: Option<Id<{ Kind::Machine }>>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Rollback {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, value_name = "UUID", help = "Restore this release, or this release of one app, instead of the one before the current")]
    pub to: Option<Uuid>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Repeat {
    #[arg(help = "The task's address, such as app:shop/process:migrate")]
    pub task: ProcessReference,
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Destroy {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Select all workloads instead of obsolete resources")]
    #[serde(default)]
    pub workloads: bool,
    #[arg(long, value_name = "RESOURCE", help = "Select retained data or a failed order by its full address in the plan (volume:data or machine:web/order:<uuid>)")]
    #[serde(default)]
    pub delete: Vec<String>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct Review {
    #[arg(long, help = "Apply the plan")]
    #[serde(skip)]
    pub apply: bool,
    #[arg(long, conflicts_with = "apply", value_name = "FILE", value_hint = ValueHint::FilePath, help = "Save the plan to this file for `apply`")]
    pub out: Option<PathBuf>,
}

impl Review {
    pub(super) async fn resolve(self, host: &Host) -> Result<Disposition, DeploymentError> {
        match (self.apply, self.out) {
            (false, None) => Ok(Disposition::Display),
            (false, Some(path)) => SavedFile::vacant(host, path).await.map(Disposition::Save),
            (true, None) => Ok(Disposition::Apply),
            (true, Some(path)) => Err(DeploymentError::Destination { name: path.display().to_string(), reason: "choose whether to apply the plan or save it for review".to_owned() }),
        }
    }
}

pub(super) enum Disposition {
    Display,
    Save(SavedFile),
    Apply,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    #[command(subcommand)]
    pub action: Option<delivery::Action>,
    #[command(flatten)]
    #[serde(default)]
    pub settings: delivery::Settings,
}

// --- [REPORTS]

report_variants!(ApplyReport {
    Receipt(runs::RunHandle),
    Applied(Applied),
    PartialPlan(report::Plan),
    Removed(retirement::Applied),
    ArchiveRemoved(removal::Removed),
    Restored(restoration::Restored),
    DataRestored(recovery::Restored),
    FormerDataRemoved(Forgotten),
} Recorded);

report_variants!(RollbackReport {
    Receipt(runs::RunHandle),
    Plan(rollback::Rollback),
    Applied(Applied),
    PartialPlan(report::Plan),
} Recorded);

report_variants!(RepeatReport {
    Receipt(runs::RunHandle),
    Plan(Repetition),
    Applied(Applied),
    PartialPlan(report::Plan),
} Recorded);

report_variants!(DestroyReport {
    Receipt(runs::RunHandle),
    Plan(Retirement),
    Removed(retirement::Applied),
} Recorded);

// --- [SAVED_PLANS]

pub(super) struct SavedFile(PathBuf);

impl SavedFile {
    async fn vacant(host: &Host, path: PathBuf) -> Result<Self, DeploymentError> {
        let file = host.root.join(&path);
        let held = zirbana_filesystem::existing(fs_err::tokio::read(&file).await)?.unwrap_or_default();
        let is_free = held.is_empty() || zirbana::decoding::read::<BTreeMap<FileKind, Value>>(&held).is_ok_and(|kinds| kinds.len() == 1);
        let refused = || DeploymentError::Destination { name: path.display().to_string(), reason: "it holds something other than a saved plan. Name another file".to_owned() };
        is_free.then_some(Self(file)).ok_or_else(refused)
    }

    async fn write(self, plan: Saved, run: &Run, document: &Document, host: &Host) -> Result<(), DeploymentError> {
        let operator = Operator::connecting(run, document, Some(target::environment(document, plan.environment())?), host);
        let contents = match seal(run, &operator, &plan).await? {
            Some(contents) => FileContents::Sealed { environment: plan.environment().clone(), contents },
            None => FileContents::Plan(Box::new(plan)),
        };
        Ok(zirbana_filesystem::replace(&self.0, Some(0o600), serde_json::to_vec_pretty(&contents)?.as_slice())?)
    }
}

#[serde_as]
#[derive(Serialize, Deserialize, strum::EnumDiscriminants)]
#[serde(rename_all = "lowercase")]
#[strum_discriminants(name(FileKind), derive(PartialOrd, Ord, Deserialize), serde(rename_all = "lowercase"))]
enum FileContents {
    Plan(Box<Saved>),
    Sealed {
        environment: Name,
        #[serde_as(as = "Base64")]
        contents: Vec<u8>,
    },
}

impl FileContents {
    const fn environment(&self) -> &Name {
        match self {
            Self::Plan(plan) => plan.environment(),
            Self::Sealed { environment, .. } => environment,
        }
    }

    async fn open(self, run: &Run, document: &Document, host: &Host) -> Result<Box<Saved>, DeploymentError> {
        match self {
            Self::Plan(plan) => Ok(plan),
            Self::Sealed { environment, contents } => {
                let operator = Operator::connecting(run, document, Some(target::environment(document, &environment)?), host);
                let plan = unseal::<Box<Saved>>(run, &operator, &contents).await?;
                let refused = || DeploymentError::Destination { name: environment.to_string(), reason: "the plan names a different environment than its saved envelope".to_owned() };
                (plan.environment() == &environment).ok_or_else(refused)?;
                Ok(plan)
            }
        }
    }
}

#[derive(Serialize, Deserialize, derive_more::From)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Saved {
    Deployment(Box<Executable>),
    #[from(skip)]
    Rollback {
        returning: rollback::Rollback,
        reviewed: Option<Box<Executable>>,
    },
    #[from(skip)]
    Repetition(Repetition),
    Removal(Retirement),
    Archive(removal::Removal),
    Restoration(Box<Restoration>),
    Recovery(Box<recovery::Restoration>),
    FormerData(Box<former::Plan>),
}

impl From<Restoration> for Saved {
    fn from(plan: Restoration) -> Self { Self::Restoration(Box::new(plan)) }
}

impl From<recovery::Restoration> for Saved {
    fn from(plan: recovery::Restoration) -> Self { Self::Recovery(Box::new(plan)) }
}

impl From<former::Plan> for Saved {
    fn from(plan: former::Plan) -> Self { Self::FormerData(Box::new(plan)) }
}

impl From<rollback::Rollback> for Saved {
    fn from(mut returning: rollback::Rollback) -> Self { Self::Rollback { reviewed: returning.reviewed.0.take(), returning } }
}

impl From<Repetition> for Saved {
    fn from(last: Repetition) -> Self { Self::Repetition(last.without_output()) }
}

impl Saved {
    pub(crate) fn bucket_restores(&self) -> impl Iterator<Item = (&Address, &RestoreConditions)> {
        let entries = if let Self::Recovery(plan) = self { plan.entries.as_slice() } else { &[] };
        entries.iter().filter_map(|entry| if let Change::Bucket { restore } = &entry.change { Some((entry.data.owner()?, restore.conditions())) } else { None })
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host, parallel: Option<NonZero<usize>>, reply: &mut dyn Reply<Apply>) -> Result<(), DeploymentError> {
        match self {
            Self::Removal(plan) => {
                let removed = plan.apply(run, document, host).await?;
                let sending = reply.send(&ApplyReport::Removed(&removed));
                DeploymentError::all(sending.err().into_iter().chain(removed.unresolved()))
            }
            Self::Archive(plan) => reply.send(&ApplyReport::ArchiveRemoved(&plan.apply(run, document, host).await?)),
            Self::Repetition(last) => deployed(Box::pin(last.apply(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Restoration(plan) => {
                let restored = Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?;
                let sending = reply.send(&ApplyReport::Restored(&restored));
                DeploymentError::all(sending.err().into_iter().chain(restored.applied.outcome.failures))
            }
            Self::Recovery(plan) => {
                let restored = Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?;
                let sending = reply.send(&ApplyReport::DataRestored(&restored));
                DeploymentError::all(sending.err().into_iter().chain(restored.failures()))
            }
            Self::FormerData(plan) => reply.send(&ApplyReport::FormerDataRemoved(&Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?)),
            Self::Deployment(plan) => deployed(Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Rollback { mut returning, reviewed } => {
                returning.reviewed = Kept(reviewed);
                deployed(Box::pin(returning.restore(&run.with_parallel(parallel), document, host)).await, reply)
            }
        }
    }

    const fn environment(&self) -> &Name {
        match self {
            Self::Deployment(plan) => &plan.environment,
            Self::Rollback { returning, .. } => &returning.environment,
            Self::Repetition(last) => &last.environment,
            Self::Removal(plan) => &plan.environment,
            Self::Archive(plan) => &plan.environment,
            Self::Restoration(plan) => &plan.environment,
            Self::Recovery(plan) => &plan.environment,
            Self::FormerData(plan) => &plan.restoration.environment,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DEPLOYMENT]

pub(super) async fn plan(Plan { environment, selected, out }: Plan, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Plan>) -> Result<(), DeploymentError> {
    let out = match (&environment, out) {
        (Target::Local, Some(_)) =>
            Err(DeploymentError::Unsupported { target: literal!(Name, LOCAL), reason: "local plans run from their own checkout. Save the plan of a named environment".to_owned() }),
        (Target::Named(_), Some(path)) => SavedFile::vacant(host, path).await.map(Some),
        (_, None) => Ok(None),
    }?;
    declared(lifetime, host, environment.name(), async |run, document| {
        let plan = crate::plan::inspect(run, document, &environment, &selected.apps.into_iter().collect(), host, out.is_some()).await?;
        let sent = reply.send(&plan);
        let written = match (out, plan) {
            (_, plan) if plan.is_partial() => Err(DeploymentError::PartialPlan(Box::new(plan))),
            (None, _) => Ok(()),
            (Some(file), report::Plan { executable: Some(Kept(executable)), .. }) => file.write(Saved::Deployment(executable), run, document, host).await,
            (Some(_), report::Plan { environment: target, .. }) => Err(DeploymentError::Unsupported {
                target,
                reason: "its network has yet to admit this computer, and `apply` reads the machines behind it only then. Apply without a saved plan".to_owned(),
            }),
        };
        DeploymentError::all([sent, written].into_iter().filter_map(Result::err))
    })
    .await
}

pub(super) async fn apply(
    Apply { environment, selected, plan, parallel, detach, handoff, recover_machine }: Apply,
    lifetime: &Run,
    host: &Host,
    reply: &mut dyn Reply<Apply>,
) -> Result<(), DeploymentError> {
    let (target, requested) = match (environment, plan, recover_machine) {
        (Some(target @ Target::Named(_)), None, Some(machine)) if selected.apps.is_empty() => (target, Either::Left(runs::Payload::RecoverMachine(machine))),
        (_, _, Some(machine)) => return Err(DeploymentError::Destination { name: machine.to_string(), reason: "select a named environment without a saved plan or individual apps".to_owned() }),
        (environment, None, None) => (environment.unwrap_or_default(), Either::Left(runs::Payload::Deploy(selected.apps.into_iter().collect()))),
        (None, Some(path), None) if selected.apps.is_empty() => {
            let bytes = lifetime.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
            let contents = zirbana::decoding::read::<FileContents>(&bytes)?;
            (Target::Named(contents.environment().clone()), Either::Right(contents))
        }
        (_, Some(_), None) => return Err(DeploymentError::Destination { name: "plan".to_owned(), reason: "the saved plan already names its environment and apps".to_owned() }),
    };
    let scope = target.name().cloned();
    defined_in(lifetime, host, scope.as_ref(), async |run, definition| {
        let submission = match (handoff, detach) {
            (true, _) => runs::Submission::Handoff,
            (false, true) => runs::Submission::Detach,
            (false, false) => runs::Submission::Follow,
        };
        let payload = match requested {
            Either::Left(payload) => payload,
            Either::Right(contents) => {
                let saved = contents.open(run, definition.document(), host).await?;
                let is_limited_removal = parallel.is_some() && matches!(*saved, Saved::Removal(_) | Saved::Archive(_));
                let refused = || DeploymentError::Destination { name: "parallel".to_owned(), reason: "a removal takes no limit of concurrent operations".to_owned() };
                (!is_limited_removal).ok_or_else(refused)?;
                runs::Payload::Saved(saved)
            }
        };
        let result = Box::pin(runs::submit(run, (definition.document(), Some(definition.positions())), (target, payload), host, parallel, submission)).await?;
        recorded(reply, result)
    })
    .await
}

pub(super) async fn deliver(Delivery { action, settings }: Delivery, run: &Run, host: &Host, reply: &mut dyn Reply<Delivery>) -> Result<(), DeploymentError> {
    run.connected(async |lifetime| Box::pin(delivery::deliver(lifetime, host, settings, action, reply)).await).await
}

// --- [REVIEWS]

pub(super) async fn rollback(Rollback { environment, to, review }: Rollback, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Rollback>) -> Result<(), DeploymentError> {
    let mode = review.resolve(host).await?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let plan = rollback::plan(run, document, &environment, host, to).await?;
        let unresolved = plan.is_partial().then_some(DeploymentError::Unresolved("rollback observations"));
        let mode = match mode {
            Disposition::Save(_) if unresolved.is_some() => Disposition::Display,
            mode => mode,
        };
        Box::pin(reviewed(mode, plan, unresolved, run, document, host, reply)).await
    })
    .await
}

pub(super) async fn repeat(Repeat { task, environment, review }: Repeat, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Repeat>) -> Result<(), DeploymentError> {
    let mode = review.resolve(host).await?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let last = repetition(run, document, &environment, host, task).await?;
        Box::pin(reviewed(mode, last, None, run, document, host, reply)).await
    })
    .await
}

pub(super) async fn destroy(Destroy { environment, workloads, delete, review }: Destroy, lifetime: &Run, host: &Host, reply: &mut dyn Reply<Destroy>) -> Result<(), DeploymentError> {
    let selection = match (workloads, delete) {
        (false, data) => Selection::Obsolete { data: data.into_iter().collect() },
        (true, data) if data.is_empty() => Selection::Workloads,
        (true, _) => return Err(DeploymentError::Destination { name: environment.to_string(), reason: "choose all workloads or name obsolete data to delete".to_owned() }),
    };
    let mode = review.resolve(host).await?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let plan = run.bounded(async || retirement::plan(run, document, &environment, host, selection).await).await?;
        let unresolved = plan.is_partial().then_some(DeploymentError::Unresolved("removal observations"));
        Box::pin(reviewed(mode, plan, unresolved, run, document, host, reply)).await
    })
    .await
}

// --- [RESPONSES]

fn recorded<R: Request>(reply: &mut dyn Reply<R>, (rendered, failure): (runs::Rendered, Option<DeploymentError>)) -> Result<(), DeploymentError>
where for<'item> R::Item<'item>: From<&'item runs::Rendered> {
    let sent = reply.send(&(&rendered).into());
    DeploymentError::all(failure.into_iter().chain(sent.err()))
}

pub(super) async fn reviewed<Reviewed: Into<Saved> + 'static, R: Request>(
    mode: Disposition,
    plan: Reviewed,
    unresolved: Option<DeploymentError>,
    run: &Run,
    document: &Document,
    host: &Host,
    reply: &mut dyn Reply<R>,
) -> Result<(), DeploymentError>
where
    for<'item> R::Item<'item>: From<&'item Reviewed> + From<&'item runs::Rendered>,
{
    let out = match mode {
        Disposition::Apply => {
            let saved = plan.into();
            let target = Target::Named(saved.environment().clone());
            let result = Box::pin(runs::submit(run, (document, None), (target, runs::Payload::Saved(Box::new(saved))), host, None, runs::Submission::Follow)).await?;
            return recorded(reply, result);
        }
        Disposition::Display => None,
        Disposition::Save(file) => Some(file),
    };
    let sent = reply.send(&(&plan).into());
    let written = OptionFuture::from(out.map(|file| file.write(plan.into(), run, document, host))).await;
    DeploymentError::all(sent.err().into_iter().chain(written.and_then(Result::err)).chain(unresolved))
}

pub(crate) fn deployed<R: Request>(result: Result<Applied, DeploymentError>, reply: &mut dyn Reply<R>) -> Result<(), DeploymentError>
where for<'item> R::Item<'item>: From<&'item Applied> + From<&'item report::Plan> {
    match result {
        Err(DeploymentError::PartialPlan(plan)) => {
            let sending = reply.send(&plan.as_ref().into());
            DeploymentError::all(sending.err().into_iter().chain([DeploymentError::PartialPlan(plan)]))
        }
        Ok(Applied { outcome, .. }) if outcome.failures.iter().any(DeploymentError::needs_group) => DeploymentError::all(outcome.failures),
        result => {
            let applied = result?;
            let sending = reply.send(&(&applied).into());
            DeploymentError::all(sending.err().into_iter().chain(applied.outcome.failures))
        }
    }
}
