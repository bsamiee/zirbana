use core::cell::RefCell;
use core::{error::Error, future::ready, num::NonZero, str::FromStr};
use std::collections::BTreeMap;
use std::env;

use futures::future::{OptionFuture, join};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::de::IntoDeserializer;
use serde::{Deserialize, Serialize};
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::delivery::{self, Branch, Repository};
use zirbana::project::Document;
use zirbana::{names::Name, quantities::Duration, reference::Address};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::actions::{self, Event, workflow::Workflow};
use zirbana_code_hosts::github::{GitHub, GitHubError, PullRequest, RepositoryName};
use zirbana_state::Partition;
use zirbana_state::records::Fingerprint;

use self::preview::{Active, Preview, Previews, Summary};
use self::records::{Entry, Journal, Progress};
use self::workflow::Pipeline;
use super::redeployment::RedeploymentError;
use super::{Applied, Terms};
use crate::accounts::credentials::DOPPLER_TOKEN;
use crate::changes::comparison::Field;
use crate::definition::target::Apps;
use crate::definition::{Definition, EvaluationError, Language, install};
use crate::errors::both;
use crate::host::{DefinitionSource, Host, Run};
use crate::operator::{Context, Operator};
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::{Intended, Original, Purpose, Review, drift};
use crate::{DeploymentError, FailureClass, retirement};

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
    #[arg(long, global = true, help = "Production environment. Defaults to `ZIRBANA_DELIVERY_ENVIRONMENT`, then to the definition")]
    pub environment: Option<Name>,
    #[arg(long, global = true, help = "Repository as owner/name, that of the Actions job or this checkout when omitted")]
    pub repository: Option<Repository>,
    #[arg(long, global = true, help = "Production branch. Defaults to `ZIRBANA_DELIVERY_BRANCH`, then to the definition and the repository")]
    pub branch: Option<Branch>,
    #[arg(long, global = true, help = "Environment that previews are made from. Defaults to `ZIRBANA_DELIVERY_PREVIEW`, then to the definition")]
    pub preview: Option<Name>,
    #[arg(long, global = true, help = "Longest life of a preview from the opening of its pull request. Defaults to `ZIRBANA_DELIVERY_PREVIEW_FOR`, then to the definition")]
    pub preview_for: Option<Duration>,
    #[arg(long, global = true, help = "Environment whose last complete release is promoted, by digest. The pipeline then delivers there first")]
    pub from: Option<Name>,
}

impl Settings {
    fn variables() -> Result<Self, ReconcileError> {
        Ok(Self { environment: variable(ENVIRONMENT)?, repository: None, branch: variable(BRANCH)?, preview: variable(PREVIEW)?, preview_for: variable(PREVIEW_FOR)?, from: variable(FROM)? })
    }

    fn or(self, below: Self) -> Self {
        Self {
            environment: self.environment.or(below.environment),
            repository: self.repository.or(below.repository),
            branch: self.branch.or(below.branch),
            preview: self.preview.or(below.preview),
            preview_for: self.preview_for.or(below.preview_for),
            from: self.from.or(below.from),
        }
    }
}

impl From<&delivery::GitHub> for Settings {
    fn from(delivery::GitHub { production, repository, branch, preview, .. }: &delivery::GitHub) -> Self {
        let (template, lifetime) = preview.as_ref().map(|policy| (policy.environment.name().clone(), policy.lifetime)).unzip();
        Self { environment: Some(production.name().clone()), repository: repository.clone(), branch: branch.clone(), preview: template, preview_for: lifetime, from: None }
    }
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
#[non_exhaustive]
pub enum ReconcileError {
    #[error("the variable `{name}` holds no usable value")]
    Variable { name: &'static str, source: Box<dyn Error + Send + Sync> },
    #[error("declare {setting} or pass it to --{option}")]
    Undeclared { setting: &'static str, option: &'static str },
    #[error("no definition file names a language. Pass it to --language")]
    Language,
    #[error("GitHub event {0} does not select a delivery operation")]
    Event(String),
    #[error("the selected GitHub revision changed while delivery prepared it")]
    RevisionAdvanced,
    #[error("{from} no longer runs the whole release of commit {}, which this job promotes. Go on with the run that released there last", commit.id)]
    Superseded { from: Name, commit: Commit },
    #[error("the deployment plan changed after the GitHub plan was reviewed")]
    PlanAdvanced,
    #[error("GitHub delivery {run} {outcome}, and this job does not repeat it. Re-run all jobs to plan it again")]
    Ended { run: NonZero<u64>, outcome: String },
    #[error("{environment} differs from commit {} in {}", commit.id, changes.iter().format(", "))]
    Drifted { environment: Name, commit: Commit, changes: NEVec<Address> },
    #[error("a preview template and lifetime must be provided together")]
    PreviewSettings,
    #[error("preview template {template} needs {requirement}")]
    Template { template: Name, requirement: &'static str },
    #[error("the preview expired at {0}")]
    Expired(Timestamp),
    #[error("the preview expiry exceeds the timestamp range")]
    Expiry(#[from] jiff::Error),
    #[error("preview {0} changed after it was observed")]
    Changed(NonZero<u64>),
    #[error("preview {0} is being removed. Run delivery drift to finish removal before planning again")]
    Removing(Name),
    #[error("preview name {0} is already assigned to another preview")]
    Occupied(Name),
    #[error("preview template shares {0}. Declare resources that each preview can create and remove")]
    Shared(Address),
}

impl From<ReconcileError> for DeploymentError {
    fn from(error: ReconcileError) -> Self {
        let class = match error {
            ReconcileError::RevisionAdvanced
            | ReconcileError::Superseded { .. }
            | ReconcileError::PlanAdvanced
            | ReconcileError::Expired(_)
            | ReconcileError::Changed(_)
            | ReconcileError::Removing(_) => FailureClass::Retry,
            ReconcileError::Variable { .. }
            | ReconcileError::Undeclared { .. }
            | ReconcileError::Language
            | ReconcileError::Event(_)
            | ReconcileError::Ended { .. }
            | ReconcileError::Drifted { .. }
            | ReconcileError::PreviewSettings
            | ReconcileError::Template { .. }
            | ReconcileError::Expiry(_)
            | ReconcileError::Occupied(_)
            | ReconcileError::Shared(_) => FailureClass::Refused,
        };
        Self::foreign(class, error)
    }
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum Report {
    #[schemars(with = "BTreeMap<String, serde_json::Value>")]
    Workflow(Box<Workflow>),
    Plan(Box<Plan>),
    Preview(Summary),
    Drift(Box<drift::Report>),
    Applied(Box<Applied>),
    PartialPlan(Box<Plan>),
    Removed(retirement::Applied),
}

impl Report {
    fn into_failures(self) -> Vec<DeploymentError> {
        match self {
            Self::Plan(plan) if plan.is_partial() => vec![PartialPlan(plan).into()],
            Self::PartialPlan(plan) => vec![PartialPlan(plan).into()],
            Self::Applied(applied) => applied.outcome.into_errors().collect(),
            Self::Removed(removed) => removed.unresolved(),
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

enum Candidate<'run> {
    Production { operator: &'run Operator<'run>, source: Commit },
    Preview { previews: Previews<'run>, trusted: Commit, document: Box<Document>, active: Box<Active<()>> },
}

impl Candidate<'_> {
    fn target(&self) -> &Name {
        match self {
            Self::Production { operator, .. } => operator.name(),
            Self::Preview { active, .. } => active.name(),
        }
    }

    fn source(&self) -> Commit {
        match self {
            Self::Production { source, .. } => *source,
            Self::Preview { active, .. } => active.preview.source,
        }
    }

    fn preview(&self) -> Option<Preview> { if let Self::Preview { active, .. } = self { Some(active.preview) } else { None } }

    fn subject(&self) -> Result<Fingerprint, DeploymentError> {
        Ok(match self {
            Self::Production { source, .. } => Fingerprint::of(source),
            Self::Preview { previews, trusted, active, .. } => Fingerprint::of(&(trusted, active, previews.prior(active.preview).collect::<Vec<_>>())),
        }?)
    }

    fn located(&self, error: DeploymentError) -> DeploymentError {
        match self {
            Self::Production { .. } => error,
            Self::Preview { active, .. } => active.failing()(error),
        }
    }

    async fn require_current(&self, delivery: &Delivery<'_>) -> Result<(), DeploymentError> {
        let is_current = match self {
            Self::Production { operator, source } => match &delivery.from {
                Some(from) => {
                    let state = operator.operator(from)?.state().await?;
                    return state.releases.has_tested(*source, delivery.release).ok_or_else(|| ReconcileError::Superseded { from: from.clone(), commit: *source }.into());
                }
                None => delivery.head(operator.run).await? == *source,
            },
            Self::Preview { previews, trusted, active, .. } => {
                let (run, preview) = (previews.operator.run, active.preview);
                let (pull, head) = join(delivery.pull(run, preview.pull), delivery.head(run)).await;
                let (pull, head) = both(pull, head)?;
                (Timestamp::now() < preview.expires).ok_or(ReconcileError::Expired(preview.expires))?;
                head == *trusted && matches!(pull, Pull::Stage(_, latest) if latest == preview)
            }
        };
        is_current.ok_or_else(|| ReconcileError::RevisionAdvanced.into())
    }

    async fn staged<T>(&self, delivery: &Delivery<'_>, work: impl AsyncFnOnce(&Operator<'_>, &Intended<'_>, Option<Original<'_>>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match self {
            Self::Production { operator, .. } => {
                let state = operator.state().await?;
                state.require_delivery(operator.name())?;
                self.require_current(delivery).await?;
                let intended = match &delivery.from {
                    Some(from) => operator.promoting(&state, operator.tested(from, &Apps::new()).await?.releases).await?,
                    None => operator.intended().await?,
                };
                Box::pin(work(operator, &intended, None)).await
            }
            Self::Preview { previews, document, active, .. } => {
                let operator = previews.operator;
                let source = operator.run.bounded(async || Ok::<_, DeploymentError>(delivery.checkout(active.preview.source).await?)).await?;
                let host = operator.host.staged(source.path().to_owned());
                let staged = Context::new(operator.run, &host, document).with_positions(operator.positions).operator(active.name())?;
                let intended = staged.intended().await?;
                Box::pin(work(&staged, &intended, previews.original(active))).await
            }
        }
    }

    async fn release(&self, delivery: &Delivery<'_>, approval: Option<Fingerprint>, publication: Option<(Uuid, NonZero<u64>)>) -> Result<(Applied, Option<Active>), DeploymentError> {
        let releasing = self.staged(delivery, async |operator, intended, original| {
            let kept = match approval {
                Some(approval) => Some(first_key(&operator.partition().await?, approval)),
                None => None,
            };
            let key = match &kept {
                Some(kept) => operator.run.bounded(async || Ok::<_, DeploymentError>(kept.read().await?)).await?.map(SecretString::from),
                None => None,
            };
            let purpose = approval.map_or(Purpose::Release, |_| Purpose::Deliver(key.as_ref()));
            let proposal = operator.plan(intended, Review { purpose, original, ..Review::default() }).await?;
            if approval.is_some() {
                (proposal.approval(&self.subject()?)? == approval).ok_or(ReconcileError::PlanAdvanced)?;
            }
            self.require_current(delivery).await?;
            let terms = Terms { source: Some(self.source()), publication: publication.map(|(publication, _)| publication), expected: proposal.plan.basis, .. };
            let applying = async || Box::pin(proposal.under(terms).apply()).await;
            let released = match self {
                Self::Production { .. } => (applying().await?, None),
                Self::Preview { previews, active, .. } => {
                    let (applied, active) = previews.host(active, publication, applying).await?;
                    (applied, Some(active))
                }
            };
            if let Some(kept) = kept.filter(|_| key.is_some())
                && let Err(error) = operator.run.bounded(async || Ok::<_, DeploymentError>(kept.remove().await?)).await
            {
                tracing::warn!(environment = %operator.name(), error = %std::error::Report::new(error), "the key of the first plan is still in the store");
            }
            Ok(released)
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
    pub fn of(request: &PullRequest, repository: NonZero<u64>, branch: &str, policy: Option<&'policy (Name, Duration)>, now: Timestamp) -> Result<Self, ReconcileError> {
        let PullRequest { number, created, closed, base, head, .. } = request;
        let (template, lifetime) = match (policy, head.repository) {
            _ if closed.is_some() || base.branch != branch => return Ok(Self::Retire),
            (Some(policy), Some(origin)) if origin.id == repository => policy,
            (Some(_) | None, _) => return Ok(Self::Unserved),
        };
        let expires = created.checked_add(*lifetime.as_ref())?;
        if now >= expires {
            return Ok(Self::Retire);
        }
        Ok(Self::Stage(template, Preview { source: Commit { repository, id: head.sha }, pull: *number, expires }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VARIABLES]

fn variable<T: FromStr<Err: Into<Box<dyn Error + Send + Sync>>>>(name: &'static str) -> Result<Option<T>, ReconcileError> {
    let value = env::var(name).ok().filter(|value| !value.is_empty());
    value.map(|value| value.parse().map_err(|source: T::Err| ReconcileError::Variable { name, source: source.into() })).transpose()
}

fn credential() -> Option<SecretString> { env::var(TOKEN).ok().filter(|token| !token.is_empty()).map(SecretString::from) }

fn approval() -> Option<Result<Fingerprint, serde::de::value::Error>> { env::var_os(PLAN_BASIS).map(|basis| Fingerprint::deserialize(basis.to_str().unwrap_or_default().into_deserializer())) }

// --- [ENTRY]

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, send: &mut dyn FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let settings = settings.or(Settings::variables()?);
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
    let below = declared.map_or_default(Settings::from);
    let below = Settings { repository: below.repository.filter(|_| job.is_none()), ..below };
    let Settings { environment, repository, branch, preview, preview_for, from } = settings.or(below);
    let environment = environment.ok_or(ReconcileError::Undeclared { setting: "the environment that GitHub delivers to", option: "environment" })?;
    from.as_ref().is_none_or(|from| *from != environment).ok_or_else(|| RedeploymentError::Itself(environment.clone()))?;
    let preview = match (preview, preview_for) {
        (None, None) => None,
        (template, lifetime) => Some(template.zip(lifetime).ok_or(ReconcileError::PreviewSettings)?),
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
            None => run.bounded(async || Language::project_at(&host.root).await).await?.1.ok_or(ReconcileError::Language)?,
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
    let delivery = Delivery { policy, release: variable(RELEASE)?, run, host, github, credential, scratch: TempDir::new()?, job, recorded, reports: RefCell::new(send) };
    match action {
        Action::Plan if let Some(actions::Context { event: Event::MergeGroup { .. }, commit, .. }) = &delivery.job => Box::pin(delivery.check(*commit)).await,
        Action::Plan => Box::pin(delivery.plan()).await,
        Action::Preview { number } => Box::pin(delivery.release(Some(number))).await,
        Action::Promote | Action::Pipeline(_) => Box::pin(delivery.release(None)).await,
        Action::Drift => Box::pin(delivery.watch()).await,
        Action::Report => Box::pin(async { delivery.at(delivery.trusted(None).await?, async |operator| delivery.report(operator).await).await }).await,
    }
}

fn triggered(event: Option<&Event>, branch: &Branch) -> Result<Option<Action>, ReconcileError> {
    match event {
        None | Some(Event::WorkflowDispatch { .. }) => Ok(Some(Action::Promote)),
        Some(Event::Schedule) => Ok(Some(Action::Drift)),
        Some(Event::PullRequest { number } | Event::PullRequestTarget { number }) => Ok(Some(Action::Preview { number: *number })),
        Some(Event::Push { branch: pushed, .. }) => Ok((pushed.as_deref() == Some(branch.as_ref())).then_some(Action::Promote)),
        Some(Event::MergeGroup { base }) => Ok((base == branch.as_ref()).then_some(Action::Plan)),
        Some(Event::Other(name)) => Err(ReconcileError::Event(name.clone())),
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
        let (applied, preview) = match result.map_err(DeploymentError::into_source::<PartialPlan>) {
            Ok(released) => released,
            Err(Ok(PartialPlan(plan))) => return self.send(Report::PartialPlan(plan)).map(|()| None),
            Err(Err(failure)) => return Err(failure),
        };
        let is_complete = applied.outcome.is_complete();
        match self.send(Report::Applied(Box::new(applied))) {
            Err(error) if error.class() == FailureClass::Paused => {
                tracing::warn!(error = %std::error::Report::new(error), "the release goes on after this job");
                return Ok(None);
            }
            sent => sent?,
        }
        is_complete.ok_or(DeploymentError::Unresolved("delivery rollout"))?;
        preview.as_ref().map_or(Ok(()), |active| self.send(Report::Preview(active.summary())))?;
        Ok(preview)
    }

    fn retired(&self, applied: Option<retirement::Applied>) -> Result<(), DeploymentError> { applied.map_or(Ok(()), |applied| self.send(Report::Removed(applied))) }

    async fn wait(&self, run: &Run, target: &Name, reason: &str) -> Result<(), DeploymentError> {
        tracing::warn!(environment = %target, reason, "the release goes on after this job");
        self.summarize(run, &format!("### Release of `{target}` goes on\n\n{reason}")).await
    }

    // --- [REVISIONS]

    async fn head(&self, run: &Run) -> Result<Commit, DeploymentError> { run.bounded(async || Ok(self.github.head(self.branch.as_ref()).await?)).await }

    async fn trusted(&self, production: Option<&actions::Context>) -> Result<Commit, DeploymentError> {
        let head = self.head(&self.run).await?;
        production.is_none_or(|job| job.commit == head || job.run.attempt > NonZero::<u64>::MIN).ok_or(ReconcileError::RevisionAdvanced)?;
        Ok(head)
    }

    async fn revision(&self, pull: Option<NonZero<u64>>) -> Result<Commit, DeploymentError> {
        match (pull, &self.from, &self.recorded) {
            (Some(_), ..) => self.trusted(None).await,
            (None, Some(_), Some(job)) => Ok(job.commit),
            (None, None, _) | (None, Some(_), None) => self.trusted(self.recorded.as_ref()).await,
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
            Pull::Stage(_, preview) if !is_recorded(preview) => Err(ReconcileError::RevisionAdvanced.into()),
            Pull::Stage(..) | Pull::Unserved | Pull::Retire => Ok(pull),
        }
    }

    fn production<'run>(&self, operator: &'run Operator<'run>, trusted: Commit) -> Result<Candidate<'run>, ReconcileError> {
        let is_recorded = self.recorded.as_ref().is_none_or(|job| job.commit == trusted);
        is_recorded.then_some(Candidate::Production { operator, source: trusted }).ok_or(ReconcileError::RevisionAdvanced)
    }

    // --- [RELEASES]

    async fn progress<'run>(&self, operator: &'run Operator<'run>, pull: Option<NonZero<u64>>, approval: Option<Fingerprint>) -> Result<Progress<'run>, DeploymentError> {
        let Some((job, approval)) = self.recorded.as_ref().zip(approval) else { return Ok(Progress::Unrecorded) };
        let journal = Journal::open(operator, operator.name()).await?;
        let entry = journal.reviewed(job, pull, Some(approval)).await?.ok_or_else(|| ReconcileError::Ended { run: job.run.id, outcome: "is over".to_owned() })?;
        journal.resume(self, entry).await
    }

    async fn release(&self, pull: Option<NonZero<u64>>) -> Result<(), DeploymentError> {
        let requested = approval();
        let is_refused = matches!(requested, Some(Err(_)));
        let approval = requested.and_then(Result::ok);
        (pull.is_some() || !is_refused).ok_or(ReconcileError::PlanAdvanced)?;
        if let Some(number) = pull
            && approval.is_none()
            && self.pull(&self.run, number).await? == Pull::Unserved
        {
            tracing::info!(pull = number, "gets no preview, as it comes from another repository or no template is selected");
            return Ok(());
        }
        let trusted = self.revision(pull).await?;
        let releasing = self.at(trusted, async |operator| {
            let planned = match self.progress(operator, pull, approval).await? {
                Progress::Serving(entry) => match entry.preview {
                    None => return self.hand_over(operator, entry.publication).await,
                    Some(preview) => {
                        let previews = Previews::read(operator).await?;
                        let ready = previews.ready(&entry.target, preview, entry.publication).ok_or(ReconcileError::Changed(preview.pull))?;
                        return self.retire_others(&previews, preview.pull, Some(ready)).await;
                    }
                },
                Progress::Waiting(target, reason) => return self.wait(operator.run, &target, &reason).await,
                Progress::Planned(journal, entry) => Some((journal, entry)),
                Progress::Unrecorded => None,
            };
            let candidate = match pull {
                None => self.production(operator, trusted)?,
                Some(number) => {
                    let mut previews = Previews::read(operator).await?;
                    let (template, preview) = match self.pull(operator.run, number).await? {
                        Pull::Stage(..) if is_refused => return Err(ReconcileError::PlanAdvanced.into()),
                        Pull::Stage(template, preview) => (template, preview),
                        Pull::Retire | Pull::Unserved if approval.is_some() => return Err(ReconcileError::RevisionAdvanced.into()),
                        Pull::Retire => return self.retire_others(&previews, number, None).await,
                        Pull::Unserved => return Ok(()),
                    };
                    let ending = previews.delivered(Some(self.github.id())).filter(|active| active.preview.pull == number && active.phase() == preview::Phase::Removing).collect::<Vec<_>>();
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
            planned.as_ref().is_none_or(|(_, entry)| is_planned(entry)).ok_or(ReconcileError::PlanAdvanced)?;
            let publication = planned.as_ref().map(|(_, entry)| entry.publication);
            let work = async |publication: Option<(Uuid, NonZero<u64>)>| Box::pin(candidate.release(self, approval, publication)).await;
            let released = match planned {
                Some((journal, entry)) => Box::pin(journal.execute(self, entry, work)).await,
                None => self.released(work(None).await),
            };
            let released = released.map_err(|error| candidate.located(error))?;
            match (&candidate, released) {
                (Candidate::Production { .. }, _) => OptionFuture::from(publication.map(|publication| self.hand_over(operator, publication))).await.unwrap_or(Ok(())),
                (Candidate::Preview { previews, active, .. }, Some(replacement)) => self.retire_others(previews, active.preview.pull, Some(&replacement)).await,
                (Candidate::Preview { .. }, None) => Ok(()),
            }
        });
        releasing.await
    }

    async fn hand_over(&self, operator: &Operator<'_>, publication: Uuid) -> Result<(), DeploymentError> {
        let Some(job) = &self.job else { return Ok(()) };
        let state = operator.state().await?;
        let Some(completed) = state.releases.whole().filter(|release| release.publication == Some(publication)) else { return Ok(()) };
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
        let trusted = self.trusted(None).await?;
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
                    match active.phase() {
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
                match previews.source().await? {
                    Some(source) if source != trusted => self.at(source, async |applied| self.compare(applied, source).await).await,
                    Some(_) => self.compare(operator, trusted).await,
                    None => {
                        tracing::info!(environment = %self.environment, branch = %self.branch, "no release from GitHub is applied. The report compares with the head of the branch");
                        self.compare(operator, trusted).await
                    }
                }
            };
            let drift = Box::pin(comparing).await;
            DeploymentError::all(drift.err().into_iter().chain(reporting.err()).chain(failures))
        });
        watching.await
    }

    async fn compare(&self, operator: &Operator<'_>, commit: Commit) -> Result<(), DeploymentError> {
        let intended = operator.intended().await?;
        let mut plan = Box::pin(operator.plan(&intended, Review { purpose: Purpose::Drift, ..Review::default() })).await?.plan;
        let report = plan.drift.take().ok_or_else(|| DeploymentError::Unplanned { name: self.environment.clone() })?;
        let summary = self.summarize(operator.run, &plans::drift_summary(commit, &report)).await;
        let incomplete = plan.is_partial() || !report.unread.is_empty();
        let compares_release = !incomplete && report.release.is_some();
        let differs = |field: &Field| field.is_drifted() || compares_release && field.recorded.differs(&field.declared);
        let changes = report.differences.iter().filter(|difference| difference.fields.iter().any(differs)).map(|difference| difference.address.clone()).unique();
        let drifted = NEVec::try_from_vec(changes.collect()).map(|changes| ReconcileError::Drifted { environment: self.environment.clone(), commit, changes }.into());
        let unread = incomplete.then_some(DeploymentError::Unresolved("drift observations"));
        let sent = self.send(Report::Drift(Box::new(report)));
        DeploymentError::all(sent.err().into_iter().chain(summary.err()).chain(drifted).chain(unread))
    }
}

fn first_key(environment: &Partition, approval: Fingerprint) -> zirbana_state::Document<String> { environment.document(&format!("delivery-{approval}")) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::phase::{Phase, ReleaseState};
pub use self::workflow::PipelineSettings;
