use core::cell::RefCell;
use core::{future::ready, num::NonZero};
use std::collections::BTreeMap;
use std::env;

use futures::future::{OptionFuture, join};
use futures::{StreamExt, stream};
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

use self::plans::preformatted;
use self::preview::{Active, Preview, Previews, Summary};
use self::records::{Entry, Journal, Progress};
use self::workflow::Pipeline;
use super::Applied;
use super::redeployment::require_apart;
use super::reviews::ApplyReport;
use crate::accounts::credentials::DOPPLER_TOKEN;
use crate::changes::comparison::Field;
use crate::definition::target::Apps;
use crate::definition::{Definition, EvaluationError, Language, install};
use crate::errors::both;
use crate::host::{DefinitionSource, Host, Run};
use crate::operator::{Context, Operator};
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::{Executable, Extent, Intended, Original, Provenance, Purpose, ReleaseRequest, Review, drift};
use crate::{Classified, DeploymentError, FailureClass, retirement};

// --- [MODULES] -------------------------------------------------------------------------

mod phase;
mod plans;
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

// --- [SETTINGS]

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

struct Policy {
    environment: Name,
    branch: Branch,
    preview: Option<(Name, Duration)>,
    from: Option<Name>,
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

// --- [REPORTS]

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

// --- [DELIVERIES]

#[derive(derive_more::Deref)]
struct Delivery<'run> {
    #[deref]
    policy: Policy,
    release: Option<Uuid>,
    run: Run,
    host: &'run Host,
    github: GitHub,
    credential: Option<SecretString>,
    scratch: TempDir,
    job: Option<actions::Context>,
    recorded: Option<actions::Context>,
    reports: RefCell<&'run mut dyn FnMut(&Report) -> Result<(), DeploymentError>>,
}

struct Candidate<'run> {
    operator: &'run Operator<'run>,
    source: Commit,
    staged: Option<Staged<'run>>,
}

struct Staged<'run> {
    previews: Previews<'run>,
    trusted: Commit,
    document: Document,
    active: Active,
}

impl Candidate<'_> {
    fn target(&self) -> &Name { self.staged.as_ref().map_or_else(|| self.operator.name(), |staged| staged.active.name()) }

    fn preview(&self) -> Option<Preview> { self.staged.as_ref().map(|staged| staged.active.preview) }

    fn located(&self, error: DeploymentError) -> DeploymentError {
        match &self.staged {
            None => error,
            Some(staged) => staged.active.failing()(error),
        }
    }

    async fn require_current(&self, delivery: &Delivery<'_>) -> Result<(), DeploymentError> {
        let Self { operator, source, staged } = self;
        let is_current = match (staged, &delivery.from) {
            (None, Some(from)) => {
                let state = operator.operator(from)?.state().await?;
                return state.releases.has_tested(*source, delivery.release).ok_or_else(|| {
                    let reason = format!("{from} no longer runs the whole release of commit {}, which this job promotes. Go on with the run that released there last", source.id);
                    DeploymentError::reported(FailureClass::Retry, reason)
                });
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

    async fn intending<T>(
        &self,
        delivery: &Delivery<'_>,
        saved: Option<&Executable>,
        work: impl AsyncFnOnce(&Operator<'_>, &Intended<'_>, Option<Original<'_>>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (operator, commit) = (self.operator, Some(self.source));
        let declared = || ReleaseRequest { provenance: Provenance { commit, ..Provenance::default() }, ..ReleaseRequest::default() };
        match &self.staged {
            None => {
                operator.state().await?.require_delivery(operator.name())?;
                self.require_current(delivery).await?;
                let request = match (saved, &delivery.from) {
                    (Some(saved), _) => saved.request.clone(),
                    (None, Some(from)) => {
                        let ReleaseRequest { provenance, promoted, .. } = operator.tested(from, &Apps::new()).await?;
                        ReleaseRequest { provenance: Provenance { commit, ..provenance }, promoted, ..ReleaseRequest::default() }
                    }
                    (None, None) => declared(),
                };
                let intended = operator.intended(request).await?;
                Box::pin(work(operator, &intended, None)).await
            }
            Some(Staged { previews, document, active, .. }) => {
                let source = operator.run.bounded(async || Ok::<_, DeploymentError>(delivery.checkout(self.source).await?)).await?;
                let host = operator.host.staged(source.path().to_owned());
                let staged = Context::new(operator.run, &host, document).with_positions(operator.positions).operator(active.name())?;
                let intended = staged.intended(saved.map_or_else(declared, |saved| saved.request.clone())).await?;
                Box::pin(work(&staged, &intended, previews.original(active))).await
            }
        }
    }

    async fn release(&self, delivery: &Delivery<'_>, saved: Option<&Executable>, deployment: Option<NonZero<u64>>) -> Result<(Applied, Option<Active>), DeploymentError> {
        let releasing = self.intending(delivery, saved, async |operator, intended, original| {
            let extent = Extent::Apps(saved.map_or(Purpose::Release, Purpose::Execute));
            let proposal = operator.plan(intended, Review { extent, original, .. }).await?;
            self.require_current(delivery).await?;
            let applying = async || Box::pin(proposal.apply()).await;
            match &self.staged {
                None => Ok((applying().await?, None)),
                Some(Staged { previews, active, .. }) => previews.host(active, deployment, applying).await.map(|(applied, active)| (applied, Some(active))),
            }
        });
        releasing.await
    }
}

// --- [PULL_REQUESTS]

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VARIABLES]

fn credential() -> Option<SecretString> { env::var(TOKEN).ok().filter(|token| !token.is_empty()).map(SecretString::from) }

fn approval() -> Option<Result<Uuid, uuid::Error>> { env::var_os(PLAN_BASIS).map(|basis| basis.to_str().unwrap_or_default().parse()) }

// --- [ENTRY]

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, send: &mut dyn FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let job = run.bounded(async || Ok::<_, DeploymentError>(actions::Context::current().await?)).await?;
    let event = job.as_ref().map(|job| &job.event);
    let reads_definition = match (&action, event) {
        (Some(Action::Pipeline(pipeline)), _) => !pipeline.no_definition,
        (_, None) => true,
        (_, Some(Event::PullRequest { .. })) => false,
        (_, Some(Event::Push { .. } | Event::PullRequestTarget { .. } | Event::MergeGroup { .. } | Event::Schedule | Event::WorkflowDispatch { .. } | Event::Other(_))) =>
            settings.environment.is_none(),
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

    let credential = credential();
    let connecting = run.bounded(async || {
        let client = GitHub::client(credential.as_ref())?;
        Ok::<_, DeploymentError>(match (repository, &job) {
            (Some(Repository { owner, name }), _) => GitHub::open(client, &RepositoryName { owner, name }).await?,
            (None, Some(job)) => GitHub::by_id(client, job.commit.repository).await?,
            (None, None) => GitHub::open(client, &RepositoryName::origin(&host.root)?).await?,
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
            None => run
                .bounded(async || Language::project_at(&host.root).await)
                .await?
                .1
                .ok_or_else(|| DeploymentError::reported(FailureClass::Refused, "no definition file names a language. Pass it to --language"))?,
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
    let delivery = Delivery { policy, release, run, host, github, credential, scratch: TempDir::new()?, job, recorded, reports: RefCell::new(send) };
    match action {
        Action::Plan if let Some(actions::Context { event: Event::MergeGroup { .. }, commit, .. }) = &delivery.job => Box::pin(delivery.check(*commit)).await,
        Action::Plan => Box::pin(delivery.plan()).await,
        Action::Preview { number } => Box::pin(delivery.release(Some(number))).await,
        Action::Promote | Action::Pipeline(_) => Box::pin(delivery.release(None)).await,
        Action::Drift => Box::pin(delivery.watch()).await,
        Action::Report => Box::pin(async { delivery.at(delivery.head(&delivery.run).await?, async |operator| delivery.report(operator).await).await }).await,
    }
}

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

impl Delivery<'_> {
    // --- [REPORTS]

    fn print(&self, report: &Report) -> Result<(), DeploymentError> { (self.reports.borrow_mut())(report) }

    fn send(&self, report: Report) -> Result<(), DeploymentError> {
        let printed = self.print(&report);
        DeploymentError::all(printed.err().into_iter().chain(report.into_failures()))
    }

    fn released(&self, result: Result<(Applied, Option<Active>), DeploymentError>) -> Result<Option<Active>, DeploymentError> {
        let (applied, preview) = result.map_or_else(|error| (Err(error), None), |(applied, preview)| (Ok(applied), preview));
        let report = ApplyReport::answered(applied)?;
        let is_complete = report.applied().is_none_or(|applied| applied.outcome.is_complete());
        match self.send(Report::Applied(report)) {
            Err(error) if error.class() == FailureClass::Paused => {
                tracing::warn!(%error, "the release goes on after this job");
                return Ok(None);
            }
            sent => sent?,
        }
        is_complete.ok_or(DeploymentError::unresolved("delivery rollout"))?;
        preview.as_ref().map_or(Ok(()), |active| self.send(Report::Preview(active.summary.clone())))?;
        Ok(preview)
    }

    fn retired(&self, applied: Option<retirement::Applied>) -> Result<(), DeploymentError> { applied.map_or(Ok(()), |applied| self.send(Report::Applied(applied.into()))) }

    async fn wait(&self, run: &Run, target: &Name, reason: &str) -> Result<(), DeploymentError> {
        tracing::warn!(environment = %target, reason, "the release goes on after this job");
        self.summarize(run, &format!("### Release of `{target}` goes on\n\n{reason}")).await
    }

    // --- [REVISIONS]

    async fn head(&self, run: &Run) -> Result<Commit, DeploymentError> { run.bounded(async || Ok(self.github.head(self.branch.as_ref()).await?)).await }

    async fn revision(&self, pull: Option<NonZero<u64>>) -> Result<Commit, DeploymentError> {
        let job = self.recorded.as_ref().filter(|_| pull.is_none());
        match job.filter(|_| self.from.is_some()) {
            Some(job) => Ok(job.commit),
            None => {
                let head = self.head(&self.run).await?;
                job.is_none_or(|job| job.commit == head || job.run.attempt > NonZero::<u64>::MIN).then_some(head).ok_or_else(|| Superseded::Revision.into())
            }
        }
    }

    async fn checkout(&self, source: Commit) -> Result<TempDir, GitHubError> { self.github.checkout(source, self.credential.as_ref(), self.scratch.path()).await }

    async fn at<T>(&self, source: Commit, work: impl AsyncFnOnce(&Operator<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let fetching = self.run.bounded(async || {
            let checkout = self.checkout(source).await?;
            let host = Host { root: checkout.path().to_owned(), definition: DefinitionSource::Project, ..self.host.clone() };
            Ok::<_, DeploymentError>((checkout, install(host, &[TOKEN, DOPPLER_TOKEN, zirbana_registry::AuthConfig::VARIABLE]).await?))
        });
        let (_checkout, host) = fetching.await?;
        let definition = Definition::load(&self.run, &host).await?;
        Box::pin(definition.operate(&self.run, &host, &self.environment, work)).await
    }

    async fn pull(&self, run: &Run, number: NonZero<u64>) -> Result<Pull<'_>, DeploymentError> {
        let request = run.bounded(async || Ok::<_, DeploymentError>(self.github.pull(number).await?)).await?;
        let pull = Pull::of(&request, self.github.id(), self.branch.as_ref(), self.preview.as_ref(), Timestamp::now())?;
        let is_recorded = |preview: Preview| self.recorded.as_ref().is_none_or(|job| job.commit == preview.source);
        match pull {
            Pull::Stage(_, preview) if !is_recorded(preview) => Err(Superseded::Revision.into()),
            Pull::Stage(..) | Pull::Unserved | Pull::Retire => Ok(pull),
        }
    }

    fn production<'run>(&self, operator: &'run Operator<'run>, trusted: Commit) -> Result<Candidate<'run>, DeploymentError> {
        let is_recorded = self.recorded.as_ref().is_none_or(|job| job.commit == trusted);
        is_recorded.then_some(Candidate { operator, source: trusted, staged: None }).ok_or_else(|| Superseded::Revision.into())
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
            let planned = match journal.resume(self, pull, approval).await? {
                Progress::Serving(entry) => match entry.preview {
                    None => return self.hand_over(operator, entry.id).await,
                    Some(preview) => {
                        let previews = Previews::read(operator).await?;
                        let ready = previews.ready(&entry.target, preview, entry.id).ok_or(Superseded::Preview(preview.pull))?;
                        return self.retire_others(&previews, preview.pull, Some(ready)).await;
                    }
                },
                Progress::Waiting(target, reason) => return self.wait(operator.run, &target, &reason).await,
                Progress::Planned(entry) => Some(entry),
                Progress::Unrecorded => None,
            };
            let saved = OptionFuture::from(approval.map(|approval| journal.reviewed_plan(approval))).await.transpose()?;
            let candidate = match pull {
                None => self.production(operator, trusted)?,
                Some(number) => {
                    let mut previews = Previews::read(operator).await?;
                    let (template, preview) = match self.pull(operator.run, number).await? {
                        Pull::Stage(..) if is_refused => return Err(Superseded::Plan.into()),
                        Pull::Stage(template, preview) => (template, preview),
                        Pull::Retire | Pull::Unserved if approval.is_some() => return Err(Superseded::Revision.into()),
                        Pull::Retire => return self.retire_others(&previews, number, None).await,
                        Pull::Unserved => return Ok(()),
                    };
                    let ending = previews.delivered(Some(self.github.id())).filter(|active| active.preview.pull == number && active.phase == preview::Phase::Removing).collect::<Vec<_>>();
                    if approval.is_none() && !ending.is_empty() {
                        for active in ending {
                            self.retired(previews.retire(active, Some(self), None).await?)?;
                        }
                        previews = Previews::read(operator).await?;
                    }
                    previews.stage(trusted, template, preview)?
                }
            };
            let is_planned = |entry: &Entry| (&entry.target, entry.preview) == (candidate.target(), candidate.preview());
            let is_reviewed = |saved: &Executable| (&saved.environment, saved.request.provenance.commit) == (candidate.target(), Some(candidate.source));
            (planned.as_ref().is_none_or(is_planned) && saved.as_ref().is_none_or(is_reviewed)).ok_or(Superseded::Plan)?;
            let work = async |deployment: Option<NonZero<u64>>| {
                let released = Box::pin(candidate.release(self, saved.as_ref(), deployment)).await?;
                OptionFuture::from(approval.map(|approval| journal.discard(approval))).await;
                Ok::<_, DeploymentError>(released)
            };
            let released = match planned {
                Some(entry) => Box::pin(journal.execute(self, entry, work)).await,
                None => self.released(work(None).await),
            };
            let released = released.map_err(|error| candidate.located(error))?;
            match (&candidate.staged, released) {
                (None, _) => {
                    operator.forget_inputs().await;
                    OptionFuture::from(approval.map(|release| self.hand_over(operator, release))).await.unwrap_or(Ok(()))
                }
                (Some(Staged { previews, active, .. }), Some(replacement)) => self.retire_others(previews, active.preview.pull, Some(&replacement)).await,
                (Some(_), None) => Ok(()),
            }
        });
        releasing.await
    }

    async fn hand_over(&self, operator: &Operator<'_>, release: Uuid) -> Result<(), DeploymentError> {
        let Some(job) = &self.job else { return Ok(()) };
        let state = operator.state().await?;
        let Some(completed) = state.releases.whole().filter(|completed| completed.revision.id == release) else { return Ok(()) };
        operator.run.bounded(async || Ok(job.set_output("release", &completed.revision.id.to_string()).await?)).await
    }

    async fn retire_others(&self, previews: &Previews<'_>, number: NonZero<u64>, replacement: Option<&Active>) -> Result<(), DeploymentError> {
        let delivered = previews.delivered(Some(self.github.id()));
        for active in delivered.filter(|active| active.preview.pull == number && replacement.is_none_or(|new| new.supersedes(active))) {
            self.retired(previews.retire(active, Some(self), replacement).await?)?;
        }
        Ok(())
    }

    // --- [MAINTENANCE]

    async fn report(&self, operator: &Operator<'_>) -> Result<(), DeploymentError> { Journal::open(operator, operator.name()).await?.flush(self).await }

    async fn watch(&self) -> Result<(), DeploymentError> {
        let trusted = self.head(&self.run).await?;
        let watching = self.at(trusted, async |operator| {
            let reporting = match &self.credential {
                Some(_) => self.report(operator).await,
                None => Ok(()),
            };
            let previews = match Previews::read(operator).await {
                Ok(previews) => previews,
                Err(error) => return DeploymentError::cleaned(Err(error), reporting),
            };
            let ending = stream::iter(previews.delivered(Some(self.github.id()))).map(async |active| {
                let judging = async {
                    match active.phase {
                        preview::Phase::Removing => Ok(Pull::Retire),
                        _ if active.preview.expires <= Timestamp::now() => Ok(Pull::Retire),
                        preview::Phase::Preparing | preview::Phase::Ready => self.pull(operator.run, active.preview.pull).await,
                    }
                };
                let replacement = match judging.await.map_err(active.failing())? {
                    Pull::Retire => None,
                    Pull::Unserved => return Ok(None),
                    Pull::Stage(template, preview) => {
                        let mut ready = previews.delivered(Some(self.github.id())).filter(|held| held.template == *template && held.serves(preview) && held.supersedes(active));
                        let Some(ready) = ready.next() else { return Ok(None) };
                        Some(ready)
                    }
                };
                previews.retire(active, Some(self), replacement).await
            });
            let ending = ending.buffer_unordered(operator.run.parallel.get()).map(|ended| ended.and_then(|applied| self.retired(applied)).err());
            let failures = ending.filter_map(ready).collect::<Vec<_>>().await;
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
            let drift = Box::pin(comparing).await;
            DeploymentError::all(drift.err().into_iter().chain(reporting.err()).chain(failures))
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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::phase::{Phase, ReleaseState};
pub use self::workflow::PipelineSettings;
