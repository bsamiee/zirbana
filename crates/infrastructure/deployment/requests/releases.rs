use core::{mem, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use clap::ValueHint;
use futures::future::OptionFuture;
use itertools::Either;
use nonempty_collections::NEVec;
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
use zirbana_provisioning::graph::Change;

use super::{Answer, Answered, List, Operation, Project, Reply, Single, declared, defined, operations, report_variants};
pub use crate::application::task::Repetition;
use crate::application::task::repetition;
use crate::continuity::recovery;
use crate::continuity::recovery::former::{self, Forgotten};
use crate::continuity::recovery::server;
use crate::continuity::removal;
use crate::continuity::restoration::{self, Restoration};
use crate::definition::disclosure::Kept;
use crate::definition::target::{self, Target};
use crate::development;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::report::PartialPlan;
use crate::plan::{Executable, report, seal, unseal};
use crate::releases::{Applied, delivery, promotion, rollback, runs};
use crate::retirement::{self, Retirement, Selection};
use crate::state::Snapshot;
use crate::state::plans::saving_scope;
use crate::state::release::Release;
use crate::state::work::recovery::ServerReturn;
use crate::state::work::{self, Infrastructure, continuity::DataChange};
use crate::{DeploymentError, RunHandle};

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

impl Operation for Plan {
    type Answer<'answer> = Single<report::Plan>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, selected, out } = self;
        let out = match (&environment, out) {
            (Target::Local, Some(_)) =>
                Err(DeploymentError::Unsupported { target: literal!(Name, LOCAL), reason: "local plans run from their own checkout. Save the plan of a named environment".to_owned() }),
            (Target::Named(_), Some(path)) => SavedFile::vacant(host, path).await.map(Some),
            (_, None) => Ok(None),
        }?;
        let saved = environment.name().filter(|_| out.is_some());
        declared(lifetime, host, environment.name(), async |run, document| {
            keeping_images(run, document, host, saved, async || {
                let apps = selected.apps.into_iter().collect();
                let plan = match environment.selecting(&apps)? {
                    None => development::inspect(run, document, host).await?,
                    Some(name) => crate::plan::inspect(run, document, name, &apps, host, out.is_some()).await?,
                };
                let sent = reply.send(&plan);
                let written = match (out, plan) {
                    (_, plan) if plan.is_partial() => Err(PartialPlan(Box::new(plan)).into()),
                    (None, _) => Ok(()),
                    (Some(file), report::Plan { executable: Some(Kept(executable)), .. }) => file.write(Saved::Deployment(executable), run, document, host).await,
                    (Some(_), report::Plan { environment: target, .. }) => Err(DeploymentError::Unsupported {
                        target,
                        reason: "its network has yet to admit this computer, and `apply` reads the machines behind it only then. Apply without a saved plan".to_owned(),
                    }),
                };
                Answered::with(sent, written.err())
            })
            .await
        })
        .await
    }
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
}

impl Operation for Apply {
    type Answer<'answer> = Single<ApplyReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, selected, plan, parallel, detach, handoff } = self;
        let (target, requested) = match (environment, plan) {
            (environment, None) => (environment.unwrap_or_default(), Either::Left(runs::Payload::Deploy(selected.apps.into_iter().collect()))),
            (None, Some(path)) if selected.apps.is_empty() => {
                let bytes = lifetime.bounded(async || fs_err::tokio::read(host.root.join(path)).await.map_err(DeploymentError::from)).await?;
                let contents = zirbana::decoding::read::<FileContents>(&bytes)?;
                (Target::Named(contents.environment().clone()), Either::Right(contents))
            }
            (_, Some(_)) => return Err(DeploymentError::Destination { name: "plan".to_owned(), reason: "the saved plan already names its environment and apps".to_owned() }),
        };
        let scope = target.name().cloned();
        defined(lifetime, host, scope.as_ref(), async |run, definition| {
            let submission = match (handoff, detach) {
                (true, _) => runs::Submission::Handoff,
                (false, true) => runs::Submission::Detach,
                (false, false) => runs::Submission::Follow,
            };
            let payload = match requested {
                Either::Left(payload) => payload,
                Either::Right(contents) => {
                    let saved = contents.open(run, definition.document(), host).await?;
                    let is_limited_removal = parallel.is_some() && matches!(*saved, Saved::Removal { .. } | Saved::Archive(_));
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

impl Operation for Rollback {
    type Answer<'answer> = Single<RollbackReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, to, review } = self;
        let mode = review.resolve(host).await?;
        let saved = matches!(mode, Disposition::Save(_)).then_some(&environment);
        declared(lifetime, host, Some(&environment), async |run, document| {
            keeping_images(run, document, host, saved, async || {
                let plan = rollback::plan(run, document, &environment, host, to).await?;
                let unresolved = plan.is_partial().then_some(DeploymentError::Unresolved("rollback observations"));
                let mode = match mode {
                    Disposition::Save(_) if unresolved.is_some() => Disposition::Display,
                    mode => mode,
                };
                Box::pin(reviewed(mode, plan, unresolved, run, document, host, reply)).await
            })
            .await
        })
        .await
    }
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

impl Operation for Repeat {
    type Answer<'answer> = Single<RepeatReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { task, environment, review } = self;
        let mode = review.resolve(host).await?;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let last = repetition(run, document, &environment, host, task).await?;
            Box::pin(reviewed(mode, last, None, run, document, host, reply)).await
        })
        .await
    }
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
    pub delete: Vec<Address>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

impl Operation for Destroy {
    type Answer<'answer> = Single<DestroyReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, workloads, delete, review } = self;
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
    #[serde(flatten)]
    pub settings: delivery::Settings,
}

impl Operation for Delivery {
    type Answer<'answer> = List<delivery::Report<'answer>>;

    fn project(&self) -> Project { Project::Optional }

    async fn answer(self, run: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { action, settings } = self;
        reply.send_each(async |send| run.connected(async |lifetime| Box::pin(delivery::deliver(lifetime, host, settings, action, send)).await).await).await
    }
}

// --- [REPORTS]

report_variants!(ApplyReport {
    Receipt(RunHandle),
    Applied(Applied),
    PartialPlan(report::Plan),
    Removed(retirement::Applied),
    ArchiveRemoved(removal::Removed),
    Restored(restoration::Restored),
    Withdrawn(restoration::Withdrawn),
    DataRestored(recovery::Restored),
    ServerReturned(server::Returned),
    FormerDataRemoved(Forgotten),
} Recorded);

report_variants!(RollbackReport {
    Receipt(RunHandle),
    Plan(rollback::Rollback),
    Applied(Applied),
    PartialPlan(report::Plan),
} Recorded);

report_variants!(RepeatReport {
    Receipt(RunHandle),
    Plan(Repetition),
    Applied(Applied),
    PartialPlan(report::Plan),
} Recorded);

report_variants!(DestroyReport {
    Receipt(RunHandle),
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
        plan.record(run, &operator).await?;
        let contents = match seal(run, &operator, &plan).await? {
            Some(contents) => FileContents::Sealed { environment: plan.environment().clone(), contents },
            None => FileContents::Plan(Box::new(plan)),
        };
        let bytes = serde_json::to_vec_pretty(&contents)?;
        let replacing = tokio::task::spawn_blocking(move || zirbana_filesystem::replace(&self.0, Some(0o600), bytes.as_slice()));
        Ok(replacing.await.map_err(io::Error::from)??)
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
    Promotion {
        promoted: promotion::Promotion,
        releases: BTreeMap<Name, Release>,
        reviewed: Option<Box<Executable>>,
    },
    #[from(skip)]
    Repetition(Repetition),
    #[from(skip)]
    Removal {
        plan: Retirement,
        graph: Vec<Change<Infrastructure>>,
    },
    Archive(removal::Removal),
    Restoration(Box<Restoration>),
    Withdrawal(restoration::Withdrawal),
    Recovery(Box<work::continuity::Restoration>),
    RecoveryWithdrawal(recovery::Withdrawal),
    FormerData(Box<former::Plan>),
    ServerRecovery(Box<ServerReturn>),
    ServerWithdrawal(server::Withdrawal),
    FormerServer(Box<server::Former>),
}

impl From<Restoration> for Saved {
    fn from(plan: Restoration) -> Self { Self::Restoration(Box::new(plan)) }
}

impl From<work::continuity::Restoration> for Saved {
    fn from(plan: work::continuity::Restoration) -> Self { Self::Recovery(Box::new(plan)) }
}

impl From<former::Plan> for Saved {
    fn from(plan: former::Plan) -> Self { Self::FormerData(Box::new(plan)) }
}

impl From<ServerReturn> for Saved {
    fn from(plan: ServerReturn) -> Self { Self::ServerRecovery(Box::new(plan)) }
}

impl From<server::Former> for Saved {
    fn from(plan: server::Former) -> Self { Self::FormerServer(Box::new(plan)) }
}

impl From<rollback::Rollback> for Saved {
    fn from(mut returning: rollback::Rollback) -> Self { Self::Rollback { reviewed: returning.reviewed.0.take(), returning } }
}

impl From<promotion::Promotion> for Saved {
    fn from(mut promoted: promotion::Promotion) -> Self { Self::Promotion { releases: mem::take(&mut promoted.releases.0), reviewed: promoted.reviewed.0.take(), promoted } }
}

impl From<Retirement> for Saved {
    fn from(mut plan: Retirement) -> Self { Self::Removal { graph: mem::take(&mut plan.graph.0), plan } }
}

impl From<Repetition> for Saved {
    fn from(last: Repetition) -> Self { Self::Repetition(last.without_output()) }
}

impl Saved {
    pub(crate) fn bucket_restores(&self) -> impl Iterator<Item = (&Address, &RestoreConditions)> {
        let entries = if let Self::Recovery(plan) = self { plan.entries.as_slice() } else { &[] };
        entries.iter().filter_map(|entry| if let DataChange::Bucket { restore } = &entry.change { Some((entry.data.owner()?, restore.conditions())) } else { None })
    }

    async fn record(&self, run: &Run, operator: &Operator<'_>) -> Result<(), DeploymentError> {
        match self {
            Self::Deployment(plan) | Self::Promotion { reviewed: Some(plan), .. } => Box::pin(plan.record(run, operator, BTreeSet::new())).await,
            Self::Rollback { returning, reviewed: Some(plan) } => {
                let releases = returning.apps().values().filter_map(|restored| restored.to).collect();
                Box::pin(plan.record(run, operator, releases)).await
            }
            Self::Rollback { reviewed: None, .. }
            | Self::Promotion { reviewed: None, .. }
            | Self::Repetition(_)
            | Self::Removal { .. }
            | Self::Archive(_)
            | Self::Restoration(_)
            | Self::Withdrawal(_)
            | Self::Recovery(_)
            | Self::RecoveryWithdrawal(_)
            | Self::FormerData(_)
            | Self::ServerRecovery(_)
            | Self::ServerWithdrawal(_)
            | Self::FormerServer(_) => Ok(()),
        }
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host, parallel: Option<NonZero<usize>>, reply: Reply<'_, Apply>) -> Result<Answered, DeploymentError> {
        match self {
            Self::Removal { mut plan, graph } => {
                plan.graph = Kept(graph);
                let removed = plan.apply(run, document, host).await?;
                let sent = reply.send(&ApplyReport::Removed(&removed));
                Answered::with(sent, removed.unresolved())
            }
            Self::Archive(plan) => reply.send(&ApplyReport::ArchiveRemoved(&plan.apply(run, document, host).await?)),
            Self::Repetition(last) => deployed(Box::pin(last.apply(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Restoration(plan) => {
                let restored = Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?;
                let sent = reply.send(&ApplyReport::Restored(&restored));
                Answered::with(sent, restored.applied.outcome.into_errors())
            }
            Self::Recovery(plan) => {
                let restored = Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?;
                let sent = reply.send(&ApplyReport::DataRestored(&restored));
                Answered::with(sent, restored.failures())
            }
            Self::Withdrawal(plan) => reply.send(&ApplyReport::Withdrawn(&Box::pin(plan.apply(run, document, host)).await?)),
            Self::RecoveryWithdrawal(plan) => {
                let restored = Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?;
                let sent = reply.send(&ApplyReport::DataRestored(&restored));
                Answered::with(sent, restored.failures())
            }
            Self::FormerData(plan) => reply.send(&ApplyReport::FormerDataRemoved(&Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?)),
            Self::ServerRecovery(plan) => {
                let returned = Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?;
                let sent = reply.send(&ApplyReport::ServerReturned(&returned));
                Answered::with(sent, returned.failures())
            }
            Self::ServerWithdrawal(plan) => reply.send(&ApplyReport::Withdrawn(&Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?)),
            Self::FormerServer(plan) => reply.send(&ApplyReport::FormerDataRemoved(&Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await?)),
            Self::Deployment(plan) => deployed(Box::pin(plan.apply(&run.with_parallel(parallel), document, host)).await, reply),
            Self::Rollback { mut returning, reviewed } => {
                returning.reviewed = Kept(reviewed);
                deployed(Box::pin(returning.restore(&run.with_parallel(parallel), document, host)).await, reply)
            }
            Self::Promotion { mut promoted, releases, reviewed } => {
                (promoted.releases, promoted.reviewed) = (Kept(releases), Kept(reviewed));
                deployed(Box::pin(promoted.apply(&run.with_parallel(parallel), document, host)).await, reply)
            }
        }
    }

    pub(crate) const fn release(&self) -> Option<Uuid> { if let Self::Deployment(plan) = self { Some(plan.revision.id) } else { None } }

    const fn environment(&self) -> &Name {
        match self {
            Self::Deployment(plan) => &plan.environment,
            Self::Rollback { returning, .. } => &returning.environment,
            Self::Promotion { promoted, .. } => &promoted.environment,
            Self::Repetition(last) => &last.environment,
            Self::Removal { plan, .. } => &plan.environment,
            Self::Archive(plan) => &plan.environment,
            Self::Restoration(plan) => &plan.environment,
            Self::Withdrawal(plan) => &plan.environment,
            Self::Recovery(plan) => &plan.environment.0,
            Self::RecoveryWithdrawal(plan) => &plan.environment,
            Self::FormerData(plan) => &plan.restoration.environment.0,
            Self::ServerRecovery(plan) => &plan.environment.0,
            Self::ServerWithdrawal(plan) => &plan.environment,
            Self::FormerServer(plan) => &plan.recovery.environment.0,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn keeping_images<T>(run: &Run, document: &Document, host: &Host, environment: Option<&Name>, saving: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let Some(environment) = environment else { return Box::pin(saving()).await };
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    let holder = host.claimant(format_args!("save a plan for {environment}"));
    let claiming = run.bounded(async || {
        let partition = operator.store().await?.environment(environment);
        Ok::<_, DeploymentError>(partition.claim_until::<Address, Snapshot>(saving_scope(), &holder, run.interrupted()).await?)
    });
    let claim = claiming.await?;
    let saved = Box::pin(saving()).await;
    DeploymentError::cleaned(saved, claim.release().await.map_err(DeploymentError::from))
}

fn recorded<O>(reply: Reply<'_, O>, (rendered, failure): (runs::Rendered, Option<DeploymentError>)) -> Result<Answered, DeploymentError>
where O: for<'answer> Operation<Answer<'answer>: Answer<Item: From<&'answer runs::Rendered>>> {
    let sent = reply.send(&(&rendered).into());
    Answered::with(sent, failure)
}

pub(super) async fn reviewed<Reviewed: Into<Saved> + 'static, O>(
    mode: Disposition,
    plan: Reviewed,
    unresolved: Option<DeploymentError>,
    run: &Run,
    document: &Document,
    host: &Host,
    reply: Reply<'_, O>,
) -> Result<Answered, DeploymentError>
where
    O: for<'answer> Operation<Answer<'answer>: Answer<Item: From<&'answer Reviewed> + From<&'answer runs::Rendered>>>,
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
    Answered::with(sent, written.and_then(Result::err).into_iter().chain(unresolved))
}

pub(crate) fn deployed<O>(result: Result<Applied, DeploymentError>, reply: Reply<'_, O>) -> Result<Answered, DeploymentError>
where O: for<'answer> Operation<Answer<'answer>: Answer<Item: From<&'answer Applied> + From<&'answer report::Plan>>> {
    match result.map_err(DeploymentError::into_source::<PartialPlan>) {
        Err(Ok(PartialPlan(plan))) => {
            let sent = reply.send(&plan.as_ref().into());
            Answered::with(sent, [PartialPlan(plan).into()])
        }
        Err(Err(failure)) => Err(failure),
        Ok(Applied { outcome, .. }) if outcome.errors().any(DeploymentError::needs_group) =>
            Err(NEVec::try_from_vec(outcome.into_errors().collect()).map_or(DeploymentError::Regroup, DeploymentError::from)),
        Ok(applied) => {
            let sent = reply.send(&(&applied).into());
            Answered::with(sent, applied.outcome.into_errors())
        }
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    plan: Change Plan, "Show placement, observed resources and proposed changes without applying them";
    apply: Replace Apply, "Apply the definition or a saved plan locally or on the environment's machines";
    rollback: Change Rollback, "Plan the return to an earlier release of the apps, or restore it";
    repeat: Change Repeat, "Show the last run of a task that failed or was lost, or run it again with the release of its app";
    destroy: Change Destroy, "Plan the removal of what an environment holds, or remove it";
    delivery: Replace Delivery, "Deliver an exact GitHub revision and reconcile preview lifetimes";
}
