use core::cell::RefCell;
use core::{fmt::Display, num::NonZero, ops::ControlFlow};
use std::collections::{BTreeMap, BTreeSet};
use std::env;

use futures::future::{OptionFuture, join};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::delivery::{self, Branch, Repository};
use zirbana::project::Document;
use zirbana::{names::Name, quantities::Duration};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::actions::{self, Event, workflow::Workflow};
use zirbana_code_hosts::github::{GitHub, GitHubError, PullRequest, RepositoryName};

use self::preview::{Active, Preview, Previews, Summary};
use self::records::{Entry, Journal};
use self::workflow::Pipeline;
use super::Applied;
use super::redeployment::require_apart;
use super::reviews::{ApplyReport, unadmitted};
use crate::accounts::credentials::DOPPLER_TOKEN;
use crate::changes::observation::Field;
use crate::definition::target::Apps;
use crate::definition::{Definition, EvaluationError, Language, install};
use crate::errors::both;
use crate::host::{DefinitionSource, Host, Run, boxed, each};
use crate::operator::{Context, Operator};
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::{Executable, Extent, Proposal, Provenance, Purpose, ReleaseRequest, Review, drift};
use crate::{Classified, DeploymentError, FailureClass, retirement};

// --- [MODULES] -------------------------------------------------------------------------

pub mod preview;
mod records;
mod workflow;

// --- [VALUES] --------------------------------------------------------------------------

const TOKEN: &str = "GITHUB_TOKEN";
const ENVIRONMENT: &str = "ZIRBANA_DELIVERY_ENVIRONMENT";
const BRANCH: &str = "ZIRBANA_DELIVERY_BRANCH";
const PREVIEW: &str = "ZIRBANA_DELIVERY_PREVIEW";
const PREVIEW_FOR: &str = "ZIRBANA_DELIVERY_PREVIEW_FOR";
const FROM: &str = "ZIRBANA_DELIVERY_FROM";
const RELEASE: &str = "ZIRBANA_DELIVERY_RELEASE";
const PLAN_BASIS: &str = "ZIRBANA_DELIVERY_PLAN_BASIS";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[arg(long, global = true, env = ENVIRONMENT, help = "Production environment, that of the definition when omitted")]
    pub environment: Option<Name>,
    #[arg(long, global = true, help = "Repository as owner/name, that of the Actions job or this checkout when omitted")]
    pub repository: Option<Repository>,
    #[arg(long, global = true, env = BRANCH, help = "Production branch, that of the definition or the repository when omitted")]
    pub branch: Option<Branch>,
    #[arg(long, global = true, env = PREVIEW, help = "Environment that previews are made from, that of the definition when omitted")]
    pub preview: Option<Name>,
    #[arg(long, global = true, env = PREVIEW_FOR, help = "Longest life of a preview from the opening of its pull request, that of the definition when omitted")]
    pub preview_for: Option<Duration>,
    #[arg(long, global = true, env = FROM, help = "Environment whose last complete release is promoted, by digest. The pipeline then delivers there first")]
    pub from: Option<Name>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Subcommand)]
#[serde(rename_all = "kebab-case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Action {
    #[command(about = "Plan delivery for the branch or the pull request of this event")]
    Plan,
    #[command(about = "Promote the current production branch revision")]
    Promote,
    #[command(about = "Reconcile one pull request and its preview")]
    Preview { number: NonZero<u64> },
    #[command(about = "Observe the applied release and retire expired previews")]
    Drift,
    #[command(about = "Retry pending GitHub plan comments and delivery statuses")]
    Report,
    #[command(about = "Print the GitHub Actions workflow")]
    Pipeline(PipelineSettings),
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum Report {
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    Workflow(Box<Workflow>),
    Plan(Box<Plan>),
    Preview(Summary),
    Drift(Box<drift::Report>),
    Applied(ApplyReport),
}

impl Report {
    fn into_failures(self) -> Vec<DeploymentError> {
        match self {
            Self::Plan(plan) if plan.is_partial() => vec![PartialPlan(plan.into()).into()],
            Self::Applied(report) => report.into_failures(),
            Self::Workflow(_) | Self::Plan(_) | Self::Preview(_) | Self::Drift(_) => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull<'policy> {
    Unserved,
    Stage(&'policy Name, Preview),
    Retire,
}

impl<'policy> Pull<'policy> {
    pub fn of(request: &PullRequest, repository: NonZero<u64>, branch: &str, policy: Option<&'policy (Name, Duration)>, now: Timestamp) -> Result<Self, DeploymentError> {
        let PullRequest { number, created, closed, base, head, .. } = request;
        let (template, lifetime) = match (policy, head.repository) {
            _ if closed.is_some() || base.branch != branch => return Ok(Self::Retire),
            (Some(policy), Some(origin)) if origin.id == repository => policy,
            (Some(_) | None, _) => return Ok(Self::Unserved),
        };
        let expires = created.checked_add(*lifetime.as_ref()).map_err(|error| DeploymentError::reported(FailureClass::Refused, error).during("compute when the preview expires"))?;
        if now >= expires {
            return Ok(Self::Retire);
        }
        Ok(Self::Stage(template, Preview { source: Commit { repository, id: head.sha }, pull: *number, expires }))
    }
}

struct Policy {
    environment: Name,
    branch: Branch,
    preview: Option<(Name, Duration)>,
    from: Option<Name>,
}

#[derive(Debug, thiserror::Error)]
enum Superseded {
    #[error("the selected GitHub revision changed while delivery prepared it")]
    Revision,
    #[error("the deployment plan changed after the GitHub plan was reviewed")]
    Plan,
    #[error("preview {0} changed after it was observed")]
    Preview(NonZero<u64>),
}

impl Classified for Superseded {
    fn class(&self) -> FailureClass { FailureClass::Retry }
}

struct Candidate<'run> {
    operator: &'run Operator<'run>,
    source: Commit,
    staged: Option<Staged<'run>>,
}

impl Candidate<'_> {
    fn target(&self) -> &Name { self.staged.as_ref().map_or_else(|| self.operator.name(), |staged| staged.active.name()) }
    fn preview(&self) -> Option<Preview> { self.staged.as_ref().map(|staged| staged.active.preview) }

    fn located(&self, error: DeploymentError) -> DeploymentError {
        match &self.staged {
            None => error,
            Some(staged) => staged.active.located(error),
        }
    }

    async fn release(&self, delivery: &Delivery<'_>, saved: Option<&Executable>, deployment: Option<NonZero<u64>>) -> (Result<Applied, DeploymentError>, Phase) {
        let releasing = self.propose(delivery, saved.map_or(Purpose::Release, Purpose::Execute), async |proposal| {
            let applying = async || boxed(|| proposal.apply()).await;
            match &self.staged {
                None => applying().await,
                Some(Staged { previews, active, .. }) => previews.host(active, deployment, applying).await,
            }
        });
        let applied = releasing.await;
        let endpoint = || self.staged.as_ref().and_then(|staged| staged.active.endpoint());
        let phase = applied.as_ref().map_or_else(|error| Phase::Failed(error.to_string()), |applied| Phase::of(&applied.outcome, endpoint()));
        (applied, phase)
    }

    async fn propose<T>(&self, delivery: &Delivery<'_>, purpose: Purpose<'_>, work: impl AsyncFnOnce(Proposal<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        delivery.recorded.as_ref().is_none_or(|job| job.commit == self.source).ok_or(Superseded::Revision)?;
        let (production, commit) = (self.operator, Some(self.source));
        let (checkout, host, staged);
        let (operator, original) = match &self.staged {
            None => {
                production.state().await?.require_delivery(production.name())?;
                self.require_current(delivery).await?;
                (production, None)
            }
            Some(Staged { previews, document, active, .. }) => {
                checkout = production.run.bounded(async || Ok::<_, DeploymentError>(delivery.github.checkout(self.source, delivery.scratch.path()).await?)).await?;
                host = production.host.staged(checkout.path().to_owned());
                staged = Context::new(production.run, &host, document).with_positions(production.positions).operator(active.name())?;
                (&staged, previews.original(active))
            }
        };
        let request = match (purpose, &delivery.from) {
            (Purpose::Execute(saved), _) => saved.request.clone(),
            (_, Some(from)) if self.staged.is_none() => {
                let ReleaseRequest { provenance, promoted, .. } = operator.tested(from, &Apps::new()).await?;
                ReleaseRequest { provenance: Provenance { commit, ..provenance }, promoted, ..ReleaseRequest::default() }
            }
            _ => ReleaseRequest { provenance: Provenance { commit, ..Provenance::default() }, ..ReleaseRequest::default() },
        };
        let intended = operator.intended(request).await?;
        let proposal = boxed(|| operator.plan(&intended, Review { extent: Extent::Apps(purpose), original, .. })).await?;
        self.require_current(delivery).await?;
        boxed(|| work(proposal)).await
    }

    async fn require_current(&self, delivery: &Delivery<'_>) -> Result<(), DeploymentError> {
        let Self { operator, source, staged } = self;
        let is_current = match (staged, &delivery.from) {
            (None, Some(from)) => {
                let is_tested = operator.operator(from)?.state().await?.releases.has_tested(*source, delivery.release);
                let reason = || format!("{from} no longer runs the whole release of commit {}, which this job promotes. Go on with the run that released there last", source.id);
                return is_tested.ok_or_else(|| DeploymentError::reported(FailureClass::Retry, reason()));
            }
            (None, None) => delivery.head(operator.run).await? == *source,
            (Some(Staged { trusted, active, .. }), _) => {
                let preview = active.preview;
                let (pull, head) = join(delivery.pull(operator.run, preview.pull), delivery.head(operator.run)).await;
                let (pull, head) = both(pull, head)?;
                (Timestamp::now() < preview.expires).ok_or_else(|| DeploymentError::reported(FailureClass::Retry, format!("the preview expired at {}", preview.expires)))?;
                head == *trusted && matches!(pull, Pull::Stage(_, latest) if latest == preview)
            }
        };
        is_current.ok_or_else(|| Superseded::Revision.into())
    }
}

struct Staged<'run> {
    previews: Previews<'run>,
    trusted: Commit,
    document: Document,
    active: Active,
}

#[derive(derive_more::Deref)]
struct Delivery<'run> {
    #[deref]
    policy: Policy,
    release: Option<Uuid>,
    run: Run,
    host: &'run Host,
    github: GitHub,
    scratch: TempDir,
    job: Option<actions::Context>,
    recorded: Option<actions::Context>,
    reports: RefCell<&'run mut dyn FnMut(&Report) -> Result<(), DeploymentError>>,
}

impl Delivery<'_> {
    fn print(&self, report: &Report) -> Result<(), DeploymentError> { (self.reports.borrow_mut())(report) }

    fn send(&self, report: Report) -> Result<(), DeploymentError> {
        let printed = self.print(&report);
        DeploymentError::all(printed.err().into_iter().chain(report.into_failures()))
    }

    async fn in_job(&self, run: &Run, write: impl AsyncFnOnce(&actions::Context) -> Result<(), GitHubError>) -> Result<(), DeploymentError> {
        match &self.job {
            Some(job) => run.bounded(async || Ok(write(job).await?)).await,
            None => Ok(()),
        }
    }

    async fn summarize(&self, run: &Run, markdown: &str) -> Result<(), DeploymentError> { self.in_job(run, async |job| job.summarize(markdown).await).await }

    async fn wait(&self, run: &Run, target: &Name, reason: &str) -> Result<(), DeploymentError> {
        tracing::warn!(environment = %target, reason, "the release goes on after this job");
        self.summarize(run, &format!("### Release of `{target}` goes on\n\n{reason}")).await
    }

    // --- [REVISIONS]

    async fn head(&self, run: &Run) -> Result<Commit, DeploymentError> { run.bounded(async || Ok(self.github.head(self.branch.as_ref()).await?)).await }

    async fn revision(&self, pull: Option<NonZero<u64>>) -> Result<Commit, DeploymentError> {
        match self.recorded.as_ref().filter(|_| pull.is_none() && self.from.is_some()) {
            Some(job) => Ok(job.commit),
            None => self.head(&self.run).await,
        }
    }

    async fn at<T>(&self, source: Commit, work: impl AsyncFnOnce(&Operator<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let fetching = self.run.bounded(async || {
            let checkout = self.github.checkout(source, self.scratch.path()).await?;
            let host = Host { root: checkout.path().to_owned(), definition: DefinitionSource::Project, ..self.host.clone() };
            Ok::<_, DeploymentError>((checkout, install(host, &[TOKEN, DOPPLER_TOKEN, zirbana_registry::AuthConfig::VARIABLE]).await?))
        });
        let (_checkout, host) = fetching.await?;
        Box::pin(self.run.operate(&host, &self.environment, work)).await
    }

    async fn pull(&self, run: &Run, number: NonZero<u64>) -> Result<Pull<'_>, DeploymentError> {
        let request = run.bounded(async || Ok::<_, DeploymentError>(self.github.pull(number).await?)).await?;
        Pull::of(&request, self.github.id(), self.branch.as_ref(), self.preview.as_ref(), Timestamp::now())
    }

    // --- [PLANS]

    async fn plan(&self) -> Result<(), DeploymentError> {
        let pull = self.recorded.as_ref().and_then(|job| job.event.pull());
        let trusted = self.revision(pull).await?;
        let planning = self.at(trusted, async |operator| {
            let (run, journal) = (operator.run, Journal::open(operator, operator.name()).await?);
            if let Some(job) = &self.recorded
                && let Some(entry) = journal.reviewed(job, pull, None).await?
            {
                let (posted, reviewed) = (journal.comment(&self.github, &entry).await, entry.approval());
                if let Some(approval) = reviewed.filter(|_| entry.workflow.attempt == job.run.attempt) {
                    let original = format!("### Delivery plan for `{}` at `{}`\n\n[Original plan]({})", entry.target, entry.source.id, entry.plan);
                    both(posted, self.summarize(run, &original).await)?;
                    return self.approve(&journal, approval, Some(&entry)).await;
                }
                posted?;
                if reviewed.is_some()
                    && let Phase::Waiting(reason) = journal.recover(self, &entry).await?
                {
                    return self.wait(run, &entry.target, &reason).await;
                }
            }
            let candidate = match pull {
                None => Candidate { operator, source: trusted, staged: None },
                Some(number) => {
                    let Pull::Stage(template, preview) = self.pull(run, number).await? else { return Ok(()) };
                    Previews::read(operator).await?.stage(trusted, template, preview)?
                }
            };
            let proposing = candidate.propose(self, Purpose::Deliver, async |Proposal { plan, executable, .. }| {
                if self.job.is_none() || plan.is_partial() {
                    return Ok((plan, None));
                }
                let saved = executable.ok_or_else(|| unadmitted(&plan.environment))?;
                run.bounded(async || Ok::<_, DeploymentError>(journal.plan(saved.revision.id).write(&saved).await?)).await?;
                Ok((plan, Some(saved.revision.id)))
            });
            let (plan, approval) = Box::pin(proposing).await.map_err(|error| candidate.located(error))?;
            let announced = match &self.recorded {
                Some(job) => self.announce(&journal, job, &candidate, &plan, approval).await,
                None => Ok(None),
            };
            let ((), entry) = both(self.send(Report::Plan(Box::new(plan))), announced)?;
            OptionFuture::from(approval.map(|approval| self.approve(&journal, approval, entry.as_ref()))).await.unwrap_or(Ok(()))
        });
        planning.await
    }

    async fn announce(&self, journal: &Journal<'_>, job: &actions::Context, candidate: &Candidate<'_>, plan: &Plan, approval: Option<Uuid>) -> Result<Option<Entry>, DeploymentError> {
        let (run, source) = (journal.operator.run, candidate.source);
        let title = format!("### Delivery plan for `{}` at `{}`\n\n[Workflow run]({})", plan.environment, source.id, job.run.url);
        let written = self.summarize(run, &preformatted(&title, plan, actions::Context::SUMMARY_LIMIT)).await;
        let posting = async {
            let pulls = match candidate.preview() {
                Some(preview) => BTreeSet::from([preview.pull]),
                None => run.bounded(async || Ok::<_, DeploymentError>(self.github.merged_pulls(source, job.event.commits(), self.branch.as_ref()).await?)).await?,
            };
            if pulls.is_empty() && (approval.is_none() || written.is_err()) {
                return Ok(None);
            }
            let entry = Entry::new(job, candidate, approval, pulls, preformatted(&title, plan, GitHub::COMMENT_LIMIT));
            journal.remember(&entry).await?;
            journal.comment(&self.github, &entry).await.map(|()| Some(entry))
        };
        both(posting.await, written).map(|(entry, ())| entry)
    }

    async fn approve(&self, journal: &Journal<'_>, approval: Uuid, entry: Option<&Entry>) -> Result<(), DeploymentError> {
        self.in_job(journal.operator.run, async |job| job.set_output("basis", &approval.to_string()).await).await?;
        if let Some(entry) = entry
            && let Err(error) = journal.publish(&self.github, entry, entry.phase.clone()).await
        {
            tracing::warn!(run = %entry.workflow.id, %error, "GitHub delivery status remains pending");
        }
        Ok(())
    }

    async fn check(&self, source: Commit) -> Result<(), DeploymentError> {
        let checking = self.at(source, async |operator| {
            let intended = operator.declared().await?;
            let plan = Box::pin(operator.plan(&intended, Review::default())).await?.plan;
            let title = format!("### Plan for `{}` with the merge group at `{}`", plan.environment, source.id);
            let written = self.summarize(operator.run, &preformatted(&title, &plan, actions::Context::SUMMARY_LIMIT)).await;
            both(self.send(Report::Plan(Box::new(plan))), written).map(drop)
        });
        checking.await
    }

    // --- [RELEASES]

    async fn release(&self, pull: Option<NonZero<u64>>) -> Result<(), DeploymentError> {
        let requested = approval();
        let is_refused = matches!(requested, Some(Err(_)));
        let approval = requested.and_then(Result::ok);
        (pull.is_some() || !is_refused).ok_or(Superseded::Plan)?;
        if let Some(number) = pull
            && approval.is_none()
            && self.pull(&self.run, number).await? == Pull::Unserved
        {
            tracing::info!(pull = number, "gets no preview, as it comes from another repository or no template is selected");
            return Ok(());
        }
        let trusted = self.revision(pull).await?;
        let releasing = self.at(trusted, async |operator| {
            let journal = Journal::open(operator, operator.name()).await?;
            let ControlFlow::Continue(planned) = Box::pin(journal.resume(self, pull, approval)).await? else { return Ok(()) };
            let saved = OptionFuture::from(approval.map(|approval| journal.reviewed_plan(approval))).await.transpose()?;
            let candidate = match pull {
                None => Candidate { operator, source: trusted, staged: None },
                Some(number) => {
                    let mut previews = Previews::read(operator).await?;
                    let (template, preview) = match self.pull(operator.run, number).await? {
                        Pull::Stage(..) if is_refused => return Err(Superseded::Plan.into()),
                        Pull::Stage(template, preview) => (template, preview),
                        Pull::Retire | Pull::Unserved if approval.is_some() => return Err(Superseded::Revision.into()),
                        Pull::Retire => return self.retire(&previews, |active| active.preview.pull == number, None).await,
                        Pull::Unserved => return Ok(()),
                    };
                    if approval.is_none() {
                        self.retire(&previews, |active| active.preview.pull == number && active.phase == preview::Phase::Removing, None).await?;
                        previews = Previews::read(operator).await?;
                    }
                    previews.stage(trusted, template, preview)?
                }
            };
            let is_planned = |entry: &Entry| (&entry.target, entry.preview) == (candidate.target(), candidate.preview());
            saved.as_ref().is_none_or(|saved| saved.request.provenance.commit == Some(candidate.source)).ok_or(Superseded::Revision)?;
            (planned.as_ref().is_none_or(is_planned) && saved.as_ref().is_none_or(|saved| saved.environment == *candidate.target())).ok_or(Superseded::Plan)?;
            let delivering = async {
                let begun = OptionFuture::from(planned.as_ref().map(|entry| journal.begin(&self.github, entry))).await.transpose()?;
                let (entry, deployment) = begun.unzip();
                let (applied, phase) = boxed(|| candidate.release(self, saved.as_ref(), deployment)).await;
                let reported = OptionFuture::from(entry.as_ref().map(|entry| journal.publish(&self.github, entry, phase.clone()))).await.transpose();
                DeploymentError::cleaned(self.released(&candidate, applied, phase).await, reported.map(drop))
            };
            boxed(|| delivering).await.map_err(|error| candidate.located(error))
        });
        releasing.await
    }

    async fn released(&self, candidate: &Candidate<'_>, applied: Result<Applied, DeploymentError>, phase: Phase) -> Result<(), DeploymentError> {
        let (operator, target, report) = (candidate.operator, candidate.target(), ApplyReport::answered(applied)?);
        let release = report.applied().and_then(|applied| Some(applied.outcome.release.as_ref()?.revision.id));
        match (phase, release) {
            (Phase::Waiting(reason), _) => DeploymentError::cleaned(self.print(&Report::Applied(report)), self.wait(operator.run, target, &reason).await),
            (Phase::Succeeded(_), Some(release)) => {
                self.send(Report::Applied(report))?;
                self.conclude(operator, target, candidate.preview(), release).await.map(drop)
            }
            _ => self.send(Report::Applied(report)).and(Err(DeploymentError::unresolved("delivery rollout"))),
        }
    }

    async fn conclude(&self, operator: &Operator<'_>, target: &Name, preview: Option<Preview>, release: Uuid) -> Result<bool, DeploymentError> {
        let Some(preview) = preview else {
            operator.forget_inputs().await;
            let is_serving = operator.state().await?.releases.whole().is_some_and(|whole| whole.revision.id == release);
            if is_serving {
                self.in_job(operator.run, async |job| job.set_output("release", &release.to_string()).await).await?;
            }
            return Ok(is_serving);
        };
        let previews = Previews::read(operator).await?;
        let Some(ready) = previews.ready(target, preview, release) else { return Ok(false) };
        self.send(Report::Preview(ready.summary.clone()))?;
        self.retire(&previews, |active| ready.supersedes(active), Some(ready)).await.map(|()| true)
    }

    async fn retire(&self, previews: &Previews<'_>, is_ending: impl Fn(&Active) -> bool, replacement: Option<&Active>) -> Result<(), DeploymentError> {
        let ending = previews.delivered(Some(self.github.id())).filter(|active| is_ending(active));
        DeploymentError::in_turn(ending.map(async |active| self.retired(previews.retire(active, Some(self), replacement).await?))).await
    }

    fn retired(&self, applied: Option<retirement::Applied>) -> Result<(), DeploymentError> { applied.map_or(Ok(()), |applied| self.send(Report::Applied(applied.into()))) }

    // --- [MAINTENANCE]

    async fn report(&self, operator: &Operator<'_>) -> Result<(), DeploymentError> { Journal::open(operator, operator.name()).await?.flush(self).await }

    async fn watch(&self) -> Result<(), DeploymentError> {
        let trusted = self.head(&self.run).await?;
        let watching = self.at(trusted, async |operator| {
            let reporting = match credential() {
                Some(_) => self.report(operator).await,
                None => Ok(()),
            };
            let retiring = async {
                let previews = Previews::read(operator).await?;
                let ending = async |active: &Active| {
                    let pull = match active.phase {
                        preview::Phase::Removing => Ok(Pull::Retire),
                        _ if active.preview.expires <= Timestamp::now() => Ok(Pull::Retire),
                        preview::Phase::Preparing | preview::Phase::Ready => self.pull(operator.run, active.preview.pull).await,
                    };
                    let replacement = match pull.map_err(|error| active.located(error))? {
                        Pull::Retire => None,
                        Pull::Unserved => return Ok(()),
                        Pull::Stage(template, preview) => match previews.delivered(Some(self.github.id())).find(|held| held.template == *template && held.serves(preview) && held.supersedes(active)) {
                            None => return Ok(()),
                            ready => ready,
                        },
                    };
                    self.retired(previews.retire(active, Some(self), replacement).await?)
                };
                DeploymentError::collected::<(), ()>(each(previews.delivered(Some(self.github.id())), operator.run.parallel, ending).await)
            };
            let retired = retiring.await;
            let comparing = async {
                let applied = operator.state().await?.releases.applied().and_then(|applied| applied.source);
                if applied.is_none() {
                    tracing::info!(environment = %self.environment, branch = %self.branch, "no release from GitHub is applied. The report compares with the head of the branch");
                }
                match applied.filter(|source| *source != trusted) {
                    Some(source) => self.at(source, async |applied| self.compare(applied, source).await).await,
                    None => self.compare(operator, trusted).await,
                }
            };
            DeploymentError::collected([Box::pin(comparing).await, reporting, retired])
        });
        watching.await
    }

    async fn compare(&self, operator: &Operator<'_>, commit: Commit) -> Result<(), DeploymentError> {
        let intended = operator.declared().await?;
        let mut plan = Box::pin(operator.plan(&intended, Review { extent: Extent::Apps(Purpose::Drift), .. })).await?.plan;
        let report = plan.drift.take().ok_or_else(|| DeploymentError::unplanned(&self.environment))?;
        let summary = self.summarize(operator.run, &preformatted(&format!("### Resource differences\n\nRelease `{}`", commit.id), &report, actions::Context::SUMMARY_LIMIT)).await;
        let incomplete = plan.is_partial() || !report.unread.is_empty();
        let compares_release = !incomplete && report.release.is_some();
        let differs = |field: &Field| field.is_drifted() || compares_release && field.recorded.differs(&field.declared);
        let changes = report.differences.iter().filter(|(_, fields)| fields.iter().any(differs)).map(|(address, _)| address).collect_vec();
        let drifted = (!changes.is_empty()).then(|| DeploymentError::refused(&self.environment, format!("differs from commit {} in {}", commit.id, changes.iter().format(", "))));
        let unread = incomplete.then_some(DeploymentError::unresolved("drift observations"));
        let sent = self.send(Report::Drift(Box::new(report)));
        DeploymentError::all(sent.err().into_iter().chain(summary.err()).chain(drifted).chain(unread))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, send: &mut dyn FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let job = run.bounded(async || Ok::<_, DeploymentError>(actions::Context::current().await?)).await?;
    let event = job.as_ref().map(|job| &job.event);
    let reads_definition = match &action {
        Some(Action::Pipeline(pipeline)) => !pipeline.no_definition,
        _ => event.is_none_or(|event| settings.environment.is_none() && !matches!(event, Event::PullRequest { .. })),
    };
    let reading = reads_definition.then(async || match Definition::load(run, host).await {
        Err(error) if matches!(error.find(), Some(EvaluationError::Missing)) && settings.environment.is_some() => Ok(None),
        loaded => loaded.map(|definition| Some(definition.into_document())),
    });
    let document = OptionFuture::from(reading).await.transpose()?.flatten();
    let run = run.within(document.as_ref().and_then(|document| document.timeout));

    let declared = document.as_ref().and_then(|document| document.delivery.as_ref()).map(|delivery::Delivery::GitHub(declared)| declared);
    let previewing = declared.and_then(|declared| declared.preview.as_ref());
    let Settings { environment, repository, branch, preview, preview_for, from } = settings;
    let environment = environment.or_else(|| Some(declared?.production.name().clone())).ok_or_else(|| undeclared("the environment that GitHub delivers to", "environment"))?;
    from.as_ref().map_or(Ok(()), |from| require_apart(from, &environment))?;
    let repository = repository.or_else(|| declared.filter(|_| job.is_none())?.repository.clone());
    let branch = branch.or_else(|| declared?.branch.clone());
    let preview = match (preview.or_else(|| Some(previewing?.environment.name().clone())), preview_for.or_else(|| Some(previewing?.lifetime))) {
        (None, None) => None,
        (template, lifetime) => Some(template.zip(lifetime).ok_or_else(|| undeclared("the template and the lifetime of previews together", "preview and --preview-for"))?),
    };

    let connecting = run.bounded(async || {
        Ok::<_, DeploymentError>(match (repository, &job) {
            (Some(Repository { owner, name }), _) => GitHub::open(credential(), &RepositoryName { owner, name }).await?,
            (None, Some(job)) => GitHub::by_id(credential(), job.commit.repository).await?,
            (None, None) => GitHub::open(credential(), &RepositoryName::origin(&host.root)?).await?,
        })
    });
    let main = |github: &GitHub| github.default_branch().parse::<Branch>();
    if let Some(Action::Pipeline(pipeline)) = action {
        let branch = match branch {
            Some(branch) => branch,
            None => main(&connecting.await?)?,
        };
        let language = match pipeline.language {
            Some(language) => language,
            None => run.bounded(async || Language::project_at(&host.root).await).await?.1.ok_or_else(|| DeploymentError::refused("language", "no definition file names it. Pass it to --language"))?,
        };
        let policy = Policy { environment, branch, preview, from };
        return send(&Report::Workflow(Box::new(Pipeline::new(pipeline, language, &policy, document.as_ref())?.workflow())));
    }

    let github = connecting.await?;
    let branch = branch.map_or_else(|| main(&github), Ok)?;
    let Some(action) = action.map_or_else(|| triggered(event, &branch), |action| Ok(Some(action)))? else { return Ok(()) };
    let is_recorded = matches!(action, Action::Plan) || approval().is_some();
    let recorded = job.clone().filter(|job| is_recorded && job.commit.repository == github.id());
    let policy = Policy { environment, branch, preview, from };
    let release = env::var(RELEASE).ok().filter(|release| !release.is_empty()).map(|release| release.parse::<Uuid>()).transpose();
    let release = release.map_err(|error| DeploymentError::refused(RELEASE, format!("the variable holds no release: {error}")))?;
    let delivery = Delivery { policy, release, run, host, github, scratch: TempDir::new()?, job, recorded, reports: RefCell::new(send) };
    match action {
        Action::Plan if let Some(actions::Context { event: Event::MergeGroup { .. }, commit, .. }) = &delivery.job => Box::pin(delivery.check(*commit)).await,
        Action::Plan => Box::pin(delivery.plan()).await,
        Action::Preview { number } => Box::pin(delivery.release(Some(number))).await,
        Action::Promote | Action::Pipeline(_) => Box::pin(delivery.release(None)).await,
        Action::Drift => Box::pin(delivery.watch()).await,
        Action::Report => Box::pin(async { delivery.at(delivery.head(&delivery.run).await?, async |operator| delivery.report(operator).await).await }).await,
    }
}

fn credential() -> Option<SecretString> { env::var(TOKEN).ok().filter(|token| !token.is_empty()).map(SecretString::from) }
fn approval() -> Option<Result<Uuid, uuid::Error>> { env::var_os(PLAN_BASIS).map(|basis| basis.to_str().unwrap_or_default().parse()) }
fn undeclared(setting: &str, option: &str) -> DeploymentError { DeploymentError::reported(FailureClass::Refused, format!("declare {setting} or pass it to --{option}")) }

fn triggered(event: Option<&Event>, branch: &Branch) -> Result<Option<Action>, DeploymentError> {
    match event {
        None | Some(Event::WorkflowDispatch { .. }) => Ok(Some(Action::Promote)),
        Some(Event::Schedule) => Ok(Some(Action::Drift)),
        Some(Event::PullRequest { number } | Event::PullRequestTarget { number }) => Ok(Some(Action::Preview { number: *number })),
        Some(Event::Push { branch: pushed, .. }) => Ok((pushed.as_deref() == Some(branch.as_ref())).then_some(Action::Promote)),
        Some(Event::MergeGroup { base }) => Ok((base == branch.as_ref()).then_some(Action::Plan)),
        Some(Event::Other(name)) => Err(DeploymentError::refused(name, "this GitHub event does not select a delivery operation")),
    }
}

fn preformatted(title: &str, report: impl Display, limit: usize) -> String {
    const MORE: &str = "\n\nSee the workflow run for the complete report.";
    let text = report.to_string().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let document = |text: &str, more: &str| format!("{title}\n\n<pre>{text}</pre>{more}\n");
    Some(document(&text, "")).filter(|whole| whole.len() <= limit).unwrap_or_else(|| {
        let room = limit.saturating_sub(document("", MORE).len());
        let start = text.split_at(text.floor_char_boundary(room)).0;
        document(start.rsplit_once('\n').map_or(start, |(lines, _)| lines), MORE)
    })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::records::{Phase, ReleaseState};
pub use self::workflow::PipelineSettings;
