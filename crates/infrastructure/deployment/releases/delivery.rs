use core::{error::Error, future::ready, num::NonZero, str::FromStr};
use std::{borrow::Cow, env};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::Deserialize;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::delivery::{self, CronExpression, ReleaseVersion, Repository};
use zirbana::project::{Document, Version};
use zirbana::{names::Name, quantities::Duration, reference::Address};
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::actions::{Context, Event};
use zirbana_code_hosts::github::{GitHub, GitHubError, PullRequest, RepositoryName};
use zirbana_state::{Claim, Value};

use self::hosting::{Approval, Reviewed};
use self::preview::{Active, Preview, State};
use self::records::{Entry, Journal, Resumed};
use self::workflow::Pipeline;
use crate::accounts::credentials::{DOPPLER_TOKEN, Secret};
use crate::definition::target::Apps;
use crate::definition::{Definition, EvaluationError, Language, install};
use crate::errors::Surrounding;
use crate::host::{DefinitionSource, Host, Run};
use crate::plan::{Intended, Proposal, Review};
use crate::releases::promotion::{self, Unpromotable};
use crate::releases::{Promotion, rollback::recorded};
use crate::requests::releases::deployed;
use crate::requests::{self, Reply, report_variants};
use crate::retirement::Applied;
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod hosting;
mod phase;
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
    #[arg(long, global = true, help = "Production environment. Defaults to `ZIRBANA_DELIVERY_ENVIRONMENT`, then to the definition")]
    pub environment: Option<Name>,
    #[arg(long, global = true, help = "Repository as owner/name, that of the Actions job or this checkout when omitted")]
    pub repository: Option<String>,
    #[arg(long, global = true, help = "Production branch. Defaults to `ZIRBANA_DELIVERY_BRANCH`, then to the definition and the repository")]
    pub branch: Option<String>,
    #[arg(long, global = true, help = "Environment that previews are made from. Defaults to `ZIRBANA_DELIVERY_PREVIEW`, then to the definition")]
    pub preview: Option<Name>,
    #[arg(long, global = true, help = "Longest life of a preview from the opening of its pull request. Defaults to `ZIRBANA_DELIVERY_PREVIEW_FOR`, then to the definition")]
    pub preview_for: Option<Duration>,
    #[arg(long, global = true, help = "Environment whose last complete release is promoted, by digest. The pipeline then delivers there first")]
    pub from: Option<Name>,
}

impl Settings {
    fn resolved(self) -> Result<Self, ReconcileError> {
        Ok(Self {
            environment: stated(self.environment, ENVIRONMENT)?,
            branch: stated(self.branch, BRANCH)?,
            preview: stated(self.preview, PREVIEW)?,
            preview_for: stated(self.preview_for, PREVIEW_FOR)?,
            from: stated(self.from, FROM)?,
            ..self
        })
    }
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
    Pipeline {
        #[arg(long)]
        runner: Option<String>,
        #[arg(long, help = "Language of the definition, read from its file when omitted")]
        language: Option<Language>,
        #[arg(long, help = "Five-field cron schedule for drift and preview expiry")]
        schedule: Option<CronExpression>,
        #[arg(long, help = "GitHub repository that publishes the engine release")]
        engine_repository: Option<Repository>,
        #[arg(long, help = "Exact engine release version to install")]
        engine_version: Option<ReleaseVersion>,
        #[arg(long, help = "GitHub Actions run ID with the private installation artifact")]
        engine_run: Option<NonZero<u64>>,
        #[serde(default)]
        #[arg(long, help = "Generate from explicit options without evaluating a definition")]
        no_definition: bool,
    },
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ReconcileError {
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    #[error("the variable `{name}` holds no usable value")]
    Variable { name: &'static str, source: Box<dyn Error + Send + Sync> },
    #[error("GitHub branch name {0} is invalid")]
    Branch(String),
    #[error("could not identify a GitHub repository; supply --repository owner/name")]
    Repository,
    #[error("select an environment or declare GitHub delivery")]
    Environment,
    #[error("declare a GitHub Actions runner or pass its label to --runner")]
    Runner,
    #[error("declare the engine release version or pass it to --engine-version")]
    EngineVersion,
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
            ReconcileError::GitHub(source) => return source.into(),
            ReconcileError::RevisionAdvanced
            | ReconcileError::Superseded { .. }
            | ReconcileError::PlanAdvanced
            | ReconcileError::Expired(_)
            | ReconcileError::Changed(_)
            | ReconcileError::Removing(_) => FailureClass::Retry,
            _ => FailureClass::Refused,
        };
        Self::foreign(class, error)
    }
}

report_variants!(Report {
    #[schemars(with = "std::collections::BTreeMap<String, serde_json::Value>")]
    Workflow(zirbana_code_hosts::github::actions::workflow::Workflow),
    #[from(skip)]
    Plan(crate::plan::report::Plan),
    Preview(preview::Summary),
    Drift(crate::plan::drift::Report),
    Applied(crate::releases::Applied),
    PartialPlan(crate::plan::report::Plan),
    Removed(Applied),
});

struct Delivery<'run> {
    run: Run,
    host: &'run Host,
    github: GitHub,
    credential: Option<SecretString>,
    scratch: TempDir,
    branch: String,
    environment: Name,
    from: Option<(Name, Option<Uuid>)>,
    preview: Option<(Name, Duration)>,
    job: Option<Context>,
    recorded: Option<Context>,
}

struct Prepared {
    run: Run,
    source: Commit,
    host: Host,
    definition: Definition,
    _checkout: TempDir,
}

// --- [PULL_REQUESTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull<'policy> {
    Unserved,
    Stage(&'policy Name, Preview),
    Retire,
}

impl<'policy> Pull<'policy> {
    pub fn of(number: NonZero<u64>, request: &PullRequest, repository: NonZero<u64>, branch: &str, policy: Option<&'policy (Name, Duration)>, now: Timestamp) -> Result<Self, ReconcileError> {
        let PullRequest { is_open, created, base, head, .. } = request;
        let (template, lifetime) = match (policy, head.repository) {
            _ if !is_open || base.branch != branch => return Ok(Self::Retire),
            (Some(policy), Some(origin)) if origin.id == repository => policy,
            (Some(_) | None, _) => return Ok(Self::Unserved),
        };
        let expires = created.checked_add(*lifetime.as_ref())?;
        if now >= expires {
            return Ok(Self::Retire);
        }
        let source = head.sha.parse().map(|id| Commit { repository, id }).map_err(|source| GitHubError::Commit { sha: head.sha.clone(), source })?;
        Ok(Self::Stage(template, Preview { source, pull: number, expires }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn variable(name: &str) -> Option<String> { env::var(name).ok().filter(|value| !value.is_empty()) }

fn credential() -> Option<SecretString> { variable(TOKEN).map(SecretString::from) }

fn stated<T: FromStr<Err: Into<Box<dyn Error + Send + Sync>>>>(given: Option<T>, name: &'static str) -> Result<Option<T>, ReconcileError> {
    let inherited = || variable(name).map(|value| value.parse().map_err(|source: T::Err| ReconcileError::Variable { name, source: source.into() })).transpose();
    given.map_or_else(inherited, |given| Ok(Some(given)))
}

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, send: &mut dyn FnMut(&Report<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let settings = settings.resolved()?;
    let job = run.bounded(async || Ok::<_, DeploymentError>(Context::current().await?)).await?;
    let event = job.as_ref().map(|job| &job.event);
    let checkout = match &action {
        Some(Action::Pipeline { no_definition, .. }) => !no_definition,
        None | Some(Action::Plan | Action::Promote | Action::Preview { .. } | Action::Drift | Action::Report) => match event {
            None => true,
            Some(Event::PullRequest { .. }) => false,
            Some(Event::Push { .. } | Event::PullRequestTarget { .. } | Event::MergeGroup { .. } | Event::Schedule | Event::WorkflowDispatch { .. } | Event::Other(_)) =>
                settings.environment.is_none(),
        },
    };
    let reading = checkout.then(async || match Definition::load(run, host).await {
        Err(error) if matches!(error.find(), Some(EvaluationError::Missing)) && settings.environment.is_some() => Ok(None),
        loaded => loaded.map(Some),
    });
    let loaded = OptionFuture::from(reading).await.transpose()?.flatten();
    let run = run.within(loaded.as_ref().and_then(|definition| definition.document().timeout));
    let document = loaded.map(Definition::into_document);
    let config = document.as_ref().and_then(|document| document.delivery.as_ref()).map(|delivery::Delivery::GitHub(config)| config);
    let policy = config.as_ref().and_then(|config| config.preview.as_ref());
    let environment = settings.environment.or_else(|| Some(config.as_ref()?.production.name().clone())).ok_or(ReconcileError::Environment)?;
    let template = settings.preview.or_else(|| policy.map(|policy| policy.environment.name().clone()));
    let preview = match (template, settings.preview_for.or_else(|| policy.map(|policy| policy.lifetime))) {
        (None, None) => None,
        (template, lifetime) => Some(template.zip(lifetime).ok_or(ReconcileError::PreviewSettings)?),
    };
    let credential = credential();
    let connect = async || {
        let client = GitHub::client(credential.as_ref())?;
        let declared = |Repository { owner, name }| RepositoryName { owner, name };
        let repository = match (settings.repository.as_deref(), &job, config.as_ref().and_then(|config| config.repository.as_ref())) {
            (Some(repository), ..) => declared(repository.parse().map_err(|_| ReconcileError::Repository)?),
            (None, Some(job), _) => return Ok(GitHub::by_id(client, job.commit.repository).await?),
            (None, None, Some(repository)) => declared(repository.clone()),
            (None, None, None) => RepositoryName::origin(&host.root)?,
        };
        Ok::<_, DeploymentError>(GitHub::open(client, &repository).await?)
    };
    let valid = |branch: String| branch.parse::<delivery::Branch>().map(|branch| branch.to_string()).map_err(|_| ReconcileError::Branch(branch));
    let named = settings.branch.or_else(|| Some(config.as_ref()?.branch.as_ref()?.to_string())).map(valid).transpose()?;
    if let Some(Action::Pipeline { runner, language, schedule, engine_repository: publisher, engine_version, engine_run, .. }) = &action {
        let branch = match named {
            Some(branch) => branch,
            None => valid(run.bounded(connect).await?.default_branch().to_owned())?,
        };
        let runner = runner.as_deref().or_else(|| Some(config.as_ref()?.runner.as_ref()?.as_ref())).ok_or(ReconcileError::Runner)?;
        let schedule = schedule.as_ref().or(config.as_ref().and_then(|config| config.drift.as_ref())).map(AsRef::as_ref);
        let engine = config.as_ref().and_then(|config| config.engine.as_ref());
        let repository = publisher.as_ref().or_else(|| engine.map(|engine| &engine.repository)).map(ToString::to_string);
        let engine_repository = repository.as_deref().or_else(|| env!("CARGO_PKG_REPOSITORY").strip_prefix("https://github.com/")).ok_or(ReconcileError::Repository)?;
        let engine_run = engine_run.or_else(|| engine.and_then(|engine| engine.run));
        let version = (engine_run.is_some() || Version::VERSION != "0.0.0").then_some(Version::VERSION);
        let engine_version = engine_version.as_ref().or_else(|| engine.map(|engine| &engine.version)).map(AsRef::as_ref).or(version).ok_or(ReconcileError::EngineVersion)?;
        let language = match language {
            Some(language) => *language,
            None => run.bounded(async || Language::project_at(&host.root).await).await?.1.ok_or(ReconcileError::Language)?,
        };
        let archives = policy.and_then(|policy| document.as_ref()?.environment(policy.data.as_ref()?.name())?.backup.as_ref()).map(|backup| Secret::from(&backup.store));
        let archives = archives.iter().flat_map(Secret::variables).map(Cow::into_owned).collect();
        let from = settings.from.as_ref();
        from.is_none_or(|from| *from != environment).ok_or_else(|| Unpromotable::Itself(environment.clone()))?;
        let pipeline = Pipeline { archives, runner, environment: &environment, from, branch: &branch, preview: preview.as_ref(), schedule, engine_repository, engine_version, engine_run, language };
        return send(&Report::Workflow(&pipeline.workflow()));
    }
    let github = run.bounded(connect).await?;
    let branch = named.map_or_else(|| valid(github.default_branch().to_owned()), Ok)?;
    let Some(action) = action.map_or_else(|| triggered(event, &branch), |action| Ok(Some(action)))? else { return Ok(()) };
    let is_recorded = matches!(action, Action::Plan) || Approval::requested();
    let recorded = job.clone().filter(|job| is_recorded && job.commit.repository == github.id());
    let release = stated(None, RELEASE)?;
    let from = settings.from.map(|from| (from, release));
    let delivery = Delivery { run, host, github, credential, scratch: TempDir::new()?, branch, environment, from, preview, job, recorded };
    match action {
        Action::Plan if let Some(Context { event: Event::MergeGroup { .. }, commit, .. }) = &delivery.job => Box::pin(delivery.check(*commit, send)).await,
        Action::Plan => Box::pin(delivery.plan(send)).await,
        Action::Preview { number } => Box::pin(delivery.reconcile(number, send)).await,
        Action::Drift => Box::pin(delivery.watch(send)).await,
        Action::Report => Box::pin(async { delivery.report(&delivery.trusted(None).await?).await }).await,
        Action::Promote | Action::Pipeline { .. } => Box::pin(delivery.promote(send)).await,
    }
}

fn triggered(event: Option<&Event>, branch: &str) -> Result<Option<Action>, ReconcileError> {
    match event {
        None | Some(Event::WorkflowDispatch { .. }) => Ok(Some(Action::Promote)),
        Some(Event::Schedule) => Ok(Some(Action::Drift)),
        Some(Event::PullRequest { number } | Event::PullRequestTarget { number }) => Ok(Some(Action::Preview { number: *number })),
        Some(Event::Push { branch: pushed, .. }) => Ok((pushed.as_deref() == Some(branch)).then_some(Action::Promote)),
        Some(Event::MergeGroup { base }) => Ok((base == branch).then_some(Action::Plan)),
        Some(Event::Other(name)) => Err(ReconcileError::Event(name.clone())),
    }
}

impl Delivery<'_> {
    // --- [REVISIONS]

    async fn head(&self, run: &Run) -> Result<Commit, DeploymentError> { run.bounded(async || Ok(self.github.head(&self.branch).await?)).await }

    async fn trusted(&self, production: Option<&Context>) -> Result<Prepared, DeploymentError> {
        let head = self.head(&self.run).await?;
        production.is_none_or(|job| job.commit == head || job.run.attempt > NonZero::<u64>::MIN).ok_or(ReconcileError::RevisionAdvanced)?;
        self.prepare(&self.run, head).await
    }

    async fn revision(&self) -> Result<Prepared, DeploymentError> {
        match (&self.from, &self.recorded) {
            (Some(_), Some(job)) => self.prepare(&self.run, job.commit).await,
            (Some(_), None) | (None, _) => self.trusted(self.recorded.as_ref()).await,
        }
    }

    async fn require_current(&self, Prepared { run, definition, host, .. }: &Prepared, source: Commit) -> Result<(), DeploymentError> {
        let Some((from, release)) = &self.from else { return (self.head(run).await? == source).ok_or_else(|| ReconcileError::RevisionAdvanced.into()) };
        let state = recorded(run, definition.document(), from, host).await?;
        state.releases.has_tested(source, *release).ok_or_else(|| ReconcileError::Superseded { from: from.clone(), commit: source }.into())
    }

    async fn intended<'definition>(&self, run: &Run, document: &'definition Document, host: &Host) -> Result<Intended<'definition>, DeploymentError> {
        match &self.from {
            None => Intended::read(run, document, &self.environment, host).await,
            Some((from, _)) => Ok(promotion::intended(run, document, (from, &self.environment), &Apps::new(), host).await?.0),
        }
    }

    async fn current(&self, run: &Run, trusted: Commit, preview: Preview) -> Result<(), DeploymentError> {
        let (pull, head) = tokio::join!(self.pull(run, preview.pull), self.head(run));
        let (pull, head) = crate::errors::both(pull, head)?;
        preview.require_live(Timestamp::now())?;
        (head == trusted && matches!(pull, Pull::Stage(_, latest) if latest == preview)).ok_or_else(|| ReconcileError::RevisionAdvanced.into())
    }

    async fn pull(&self, run: &Run, number: NonZero<u64>) -> Result<Pull<'_>, DeploymentError> {
        let request = run.bounded(async || Ok::<_, DeploymentError>(self.github.pull(number).await?)).await?;
        let pull = Pull::of(number, &request, self.github.id(), &self.branch, self.preview.as_ref(), Timestamp::now())?;
        let is_recorded = |preview: Preview| self.recorded.as_ref().is_none_or(|job| job.commit == preview.source);
        match pull {
            Pull::Stage(_, preview) if !is_recorded(preview) => Err(ReconcileError::RevisionAdvanced.into()),
            Pull::Stage(..) | Pull::Unserved | Pull::Retire => Ok(pull),
        }
    }

    async fn checkout(&self, source: Commit) -> Result<TempDir, GitHubError> { self.github.checkout(source, self.credential.as_ref(), self.scratch.path()).await }

    async fn prepare(&self, run: &Run, source: Commit) -> Result<Prepared, DeploymentError> {
        let fetching = run.bounded(async || {
            let checkout = self.checkout(source).await?;
            let host = Host { root: checkout.path().to_owned(), definition: DefinitionSource::Project, ..self.host.clone() };
            Ok::<_, DeploymentError>((checkout, install(host, &[TOKEN, DOPPLER_TOKEN, zirbana_registry::AuthConfig::VARIABLE]).await?))
        });
        let (checkout, host) = fetching.await?;
        let definition = Definition::load(run, &host).await?;
        Ok(Prepared { run: run.within(definition.document().timeout), source, host, definition, _checkout: checkout })
    }

    async fn state(&self, Prepared { run, definition, host, .. }: &Prepared) -> Result<State, DeploymentError> {
        State::read(run, definition.document(), &self.environment, host).await.map_err(|error| definition.with_source(error))
    }

    async fn approved(&self, prepared: &Prepared, pull: Option<NonZero<u64>>, approval: Option<&Approval>) -> Result<Option<(Journal, Entry)>, DeploymentError> {
        let Some((job, approval)) = self.recorded.as_ref().zip(approval) else { return Ok(None) };
        let journal = Journal::open(prepared, &self.environment).await?;
        let entry = journal.reviewed(&prepared.run, job, pull, Some(approval)).await?.ok_or_else(|| ReconcileError::Ended { run: job.run.id, outcome: "is over".to_owned() })?;
        Ok(Some((journal, entry)))
    }

    // --- [RELEASES]

    async fn promote(&self, send: &mut dyn FnMut(&Report<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let approval = Approval::received()?;
        (approval.is_some() || !Approval::requested()).ok_or(ReconcileError::PlanAdvanced)?;
        let prepared = self.revision().await?;
        let source = self.recorded.as_ref().map_or(prepared.source, |job| job.commit);
        let Prepared { run, definition, host, .. } = &prepared;
        let approved = self.approved(&prepared, None, approval.as_ref()).await?;
        if let Some((journal, entry)) = &approved {
            match journal.resume(self, &prepared, entry).await? {
                Some(Resumed::Serving) => return self.hand_over(&prepared, entry.publication).await,
                Some(Resumed::Waiting(reason)) => return self.wait(run, &entry.target, &reason).await,
                None => {}
            }
        }
        (prepared.source == source).ok_or(ReconcileError::RevisionAdvanced)?;
        let publication = approved.as_ref().map(|(_, entry)| entry.publication);
        let apply = async |publication| {
            self.require_current(&prepared, source).await?;
            crate::releases::rollback::require_delivery(run, definition.document(), &self.environment, host).await?;
            let reviewed = Reviewed::load(approval, run, definition.document(), &self.environment, host).await?;
            let intended = self.intended(run, definition.document(), host).await?;
            let proposal = Reviewed::proposal(reviewed.as_ref(), run, &intended, host, (&source, None)).await?;
            self.require_current(&prepared, source).await?;
            let release = delivered(source, &proposal, publication);
            let applied = Box::pin(proposal.apply_resolved(run, Some(release))).await?;
            Reviewed::forget(reviewed.as_ref(), run, definition.document(), &self.environment, host).await;
            Ok::<_, DeploymentError>((applied, None))
        };
        let applied = async {
            match approved {
                Some((journal, entry)) => journal.execute(run, self, entry, async |publication, _| Box::pin(apply(Some(publication))).await, send).await,
                None => released(Box::pin(apply(None)).await, send),
            }
        };
        Box::pin(applied).await.map_err(|error| definition.with_source(error).within(Some(Surrounding::of(definition.document(), &self.environment))))?;
        OptionFuture::from(publication.map(|publication| self.hand_over(&prepared, publication))).await.unwrap_or(Ok(()))
    }

    async fn hand_over(&self, Prepared { run, definition, host, .. }: &Prepared, publication: Uuid) -> Result<(), DeploymentError> {
        let Some(job) = &self.job else { return Ok(()) };
        let state = recorded(run, definition.document(), &self.environment, host).await?;
        let Some(completed) = state.releases.whole().filter(|release| release.publication == Some(publication)) else { return Ok(()) };
        run.bounded(async || Ok(job.set_output("release", &completed.revision.id.to_string()).await?)).await
    }

    async fn reconcile(&self, number: NonZero<u64>, send: &mut dyn FnMut(&Report<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let approval = Approval::received()?;
        if approval.is_none() && matches!(self.pull(&self.run, number).await?, Pull::Unserved) {
            tracing::info!(pull = number, "gets no preview, as it comes from another repository or no template is selected");
            return Ok(());
        }
        let trusted = self.trusted(None).await?;
        let Prepared { run, definition, host, .. } = &trusted;
        let approved = self.approved(&trusted, Some(number), approval.as_ref()).await?;
        if let Some((journal, entry)) = &approved {
            match journal.resume(self, &trusted, entry).await? {
                Some(Resumed::Serving) => {
                    let state = self.state(&trusted).await?;
                    let ready = entry.preview.and_then(|preview| state.ready(&entry.target, preview, entry.publication)).ok_or(ReconcileError::Changed(number))?;
                    return self.retire_others(&trusted, &state, number, Some(ready), send).await;
                }
                Some(Resumed::Waiting(reason)) => return self.wait(run, &entry.target, &reason).await,
                None => {}
            }
        }
        let document = definition.document();
        let state = self.state(&trusted).await?;
        let (template, preview) = match self.pull(run, number).await? {
            Pull::Retire | Pull::Unserved if approval.is_some() => return Err(ReconcileError::RevisionAdvanced.into()),
            Pull::Unserved => return Ok(()),
            Pull::Retire => return self.retire_others(&trusted, &state, number, None, send).await,
            Pull::Stage(..) if approval.is_none() && Approval::requested() => return Err(ReconcileError::PlanAdvanced.into()),
            Pull::Stage(template, preview) => (template, preview),
        };
        let ending = state.delivered(document, Some(self.github.id())).filter(|active| active.preview.pull == number && active.phase() == preview::Phase::Removing).collect::<Vec<_>>();
        let state = match ending.first() {
            None => state,
            Some(active) if approval.is_some() => return Err(ReconcileError::Removing(active.name().clone()).into()),
            Some(_) => {
                for active in ending {
                    retired(self.retire(&trusted, &state, active, None).await?, send)?;
                }
                self.state(&trusted).await?
            }
        };
        let ((project, active), original) = (state.stage(document, template, preview)?, state.original(document, template, preview));
        approved.as_ref().is_none_or(|(_, entry)| &entry.target == active.name() && entry.preview == Some(preview)).ok_or(ReconcileError::PlanAdvanced)?;
        let failing = active.failing();
        let rollout = async |publication| {
            let source = run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
            let host = host.staged(source.path().to_owned());
            let reviewed = Reviewed::load(approval, run, &project, active.name(), &host).await?;
            let intended = Intended::read(run, &project, active.name(), &host).await?;
            let proposal = Reviewed::proposal(reviewed.as_ref(), run, &intended, &host, (&state.subject(trusted.source, &active), original)).await?;
            let (applied, receipt) = Box::pin(state.apply(run, self, trusted.source, active, proposal, publication)).await?;
            Reviewed::forget(reviewed.as_ref(), run, &project, receipt.name(), &host).await;
            Ok::<_, DeploymentError>((applied, Some(receipt)))
        };
        let applying = async {
            match approved {
                Some((journal, entry)) => journal.execute(run, self, entry, async |stamp, id| Box::pin(rollout(Some((stamp, id)))).await, send).await,
                None => released(Box::pin(rollout(None)).await, send),
            }
        };
        let Some(replacement) = Box::pin(applying).await.map_err(|error| failing(definition.with_source(error)))? else { return Ok(()) };
        self.retire_others(&trusted, &state, number, Some(&replacement), send).await
    }

    async fn wait(&self, run: &Run, target: &Name, reason: &str) -> Result<(), DeploymentError> {
        tracing::warn!(environment = %target, reason, "the release goes on after this job");
        self.summarize(run, &format!("### Release of `{target}` goes on\n\n{reason}")).await
    }

    async fn retire_others(
        &self,
        trusted: &Prepared,
        state: &State,
        number: NonZero<u64>,
        replacement: Option<&Active>,
        send: &mut dyn FnMut(&Report<'_>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let delivered = state.delivered(trusted.definition.document(), Some(self.github.id()));
        for active in delivered.filter(|active| active.preview.pull == number && replacement.is_none_or(|new| new.supersedes(active))) {
            retired(self.retire(trusted, state, active, replacement).await?, send)?;
        }
        Ok(())
    }

    async fn retire(&self, Prepared { run, definition, host, .. }: &Prepared, state: &State, active: &Active, replacement: Option<&Active>) -> Result<Option<Applied>, DeploymentError> {
        Box::pin(state.retire(run, definition.document(), host, active, Some(self), replacement)).await.map_err(active.failing())
    }

    // --- [MAINTENANCE]

    async fn report(&self, trusted: &Prepared) -> Result<(), DeploymentError> { Journal::open(trusted, &self.environment).await?.flush(self, trusted).await }

    async fn watch(&self, send: &mut dyn FnMut(&Report<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let trusted = self.trusted(None).await?;
        let reporting = match self.credential.as_ref() {
            Some(_) => self.report(&trusted).await,
            None => Ok(()),
        };
        let state = match self.state(&trusted).await {
            Ok(state) => state,
            Err(error) => return DeploymentError::cleaned(Err(error), reporting),
        };
        let delivered = || state.delivered(trusted.definition.document(), Some(self.github.id()));
        let ending = stream::iter(delivered()).map(async |active| {
            let ended = async {
                let pull = match active.phase() {
                    preview::Phase::Removing => Pull::Retire,
                    _ if active.preview.expires <= Timestamp::now() => Pull::Retire,
                    preview::Phase::Preparing | preview::Phase::Ready => self.pull(&trusted.run, active.preview.pull).await?,
                };
                let replacement = match pull {
                    Pull::Retire => None,
                    Pull::Unserved => return Ok(None),
                    Pull::Stage(template, preview) => {
                        let Some(ready) = delivered().find(|held| held.template == *template && held.serves(preview) && held.supersedes(active)) else { return Ok(None) };
                        Some(ready)
                    }
                };
                self.retire(&trusted, &state, active, replacement).await
            };
            ended.await.map_err(active.failing())
        });
        let ending = ending.buffer_unordered(trusted.run.parallel.get()).map(|ended| ended.and_then(|applied| retired(applied, send)).err());
        let failures = ending.filter_map(ready).collect::<Vec<_>>().await;
        let drift = async {
            let source = trusted.run.bounded(async || state.source().await).await?;
            let applied = match source {
                Some(source) if source != trusted.source => self.prepare(&trusted.run, source).await?,
                Some(_) => trusted,
                None => {
                    tracing::info!(environment = %self.environment, branch = %self.branch, "no release from GitHub is applied. The report compares with the head of the branch");
                    trusted
                }
            };
            let with_source = |error| applied.definition.with_source(error);
            let intended = Intended::read(&applied.run, applied.definition.document(), &self.environment, &applied.host).await.map_err(with_source)?;
            let proposal = Box::pin(Proposal::planned(&applied.run, &intended, &Apps::new(), &applied.host, Review::Drift)).await.map_err(with_source)?;
            let plan = proposal.report();
            let report = plan.drift.as_ref().ok_or_else(|| DeploymentError::Unplanned { name: self.environment.clone() })?;
            let summary = self.summarize(&applied.run, &hosting::drift_summary(applied.source, report)).await;
            let sent = send(&Report::Drift(report));
            let incomplete = plan.is_partial() || !report.unread.is_empty();
            let compares_release = !incomplete && report.release.is_some();
            let differs = |field: &crate::changes::comparison::Field| field.is_drifted() || compares_release && field.recorded.differs(&field.declared);
            let changes = report.differences.iter().filter(|difference| difference.fields.iter().any(differs)).map(|difference| difference.address.clone()).unique();
            let drifted = NEVec::try_from_vec(changes.collect()).map(|changes| ReconcileError::Drifted { environment: self.environment.clone(), commit: applied.source, changes }.into());
            let unread = incomplete.then_some(DeploymentError::Unresolved("drift observations"));
            DeploymentError::all(sent.err().into_iter().chain(summary.err()).chain(drifted).chain(unread))
        };
        let drift = drift.await;
        DeploymentError::all(drift.err().into_iter().chain(reporting.err()).chain(failures))
    }
}

fn released(result: Result<(crate::releases::Applied, Option<Active>), DeploymentError>, send: &mut dyn FnMut(&Report<'_>) -> Result<(), DeploymentError>) -> Result<Option<Active>, DeploymentError> {
    match result {
        Err(error) => deployed(Err(error), Reply::<requests::releases::Delivery>::new(send)).map(|_| None),
        Ok((applied, preview)) => {
            let is_complete = applied.outcome.is_complete();
            match deployed(Ok(applied), Reply::<requests::releases::Delivery>::new(send)) {
                Err(error) if error.class() == FailureClass::Paused => {
                    tracing::warn!(error = %std::error::Report::new(error), "the release goes on after this job");
                    return Ok(None);
                }
                sent => sent.map(drop)?,
            }
            is_complete.ok_or(DeploymentError::Unresolved("delivery rollout"))?;
            preview.as_ref().map_or(Ok(()), |held| send(&Report::Preview(&held.summary())))?;
            Ok(preview)
        }
    }
}

fn retired(applied: Option<Applied>, send: &mut dyn FnMut(&Report<'_>) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    applied.map_or(Ok(()), |applied| {
        let sent = send(&Report::Removed(&applied));
        DeploymentError::all(sent.err().into_iter().chain(applied.unresolved()))
    })
}

async fn with_claim<A: zirbana_state::Address, V: Value, T>(claim: Claim<A, V>, work: impl AsyncFnOnce(&Claim<A, V>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let worked = Box::pin(work(&claim)).await;
    DeploymentError::cleaned(worked, claim.release().await.map_err(Into::into))
}

const fn delivered(source: Commit, proposal: &Proposal<'_>, publication: Option<Uuid>) -> Promotion {
    let expected = match &proposal.report().scope {
        crate::plan::report::Scope::Named { basis, .. } => *basis,
        crate::plan::report::Scope::Local { .. } => None,
    };
    Promotion { source: Some(source), restores: None, expected, publication }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::phase::{Phase, ReleaseState};
