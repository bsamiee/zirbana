use core::{future::ready, num::NonZero};
use std::env;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::project::Version;
use zirbana::provider::github::{self, CronExpression, ReleaseVersion, Repository};
use zirbana::{decoding::read, names::Name};
use zirbana::{quantities::Duration, reference::Address};
use zirbana_accounts::{Provider, http::Client};
use zirbana_code_hosts::{Commit, GitHub, GitHubError, PullRequest};

use self::hosting::{Approval, Reviewed};
use self::preview::{Active, Preview, State};
use self::records::{Entry, Journal, WorkflowRun};
use self::workflow::Workflow;
use crate::definition::{Definition, DefinitionError};
use crate::host::{Host, Run};
use crate::{DeploymentError, definition::packages::install};
use crate::{
    requests::releases::deployed,
    requests::{Reply, report_variants},
    retirement::Applied,
    rollout::Promotion,
};

// --- [MODULES] -------------------------------------------------------------------------

mod hosting;
pub mod preview;
mod records;
pub mod workflow;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const TOKEN: &str = "GITHUB_TOKEN";
const REVISION: &str = "ZIRBANA_DELIVERY_REVISION";
const PLAN_BASIS: &str = "ZIRBANA_DELIVERY_PLAN_BASIS";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_ENVIRONMENT")]
    pub environment: Option<Name>,
    #[arg(long, global = true, env = "GITHUB_REPOSITORY", help = "Repository as owner/name, inferred from this checkout when omitted")]
    pub repository: Option<String>,
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_BRANCH", help = "Production branch, using the repository default when omitted")]
    pub branch: Option<String>,
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_PREVIEW", help = "Named environment used as an isolated preview template")]
    pub preview: Option<Name>,
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_PREVIEW_FOR", help = "Maximum preview lifetime from pull request creation")]
    pub preview_for: Option<Duration>,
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
    #[error("GitHub event {0} does not select a delivery operation")]
    Event(String),
    #[error("could not read the GitHub event's payload")]
    EventPayload(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error("the selected GitHub revision changed while delivery prepared it")]
    RevisionAdvanced,
    #[error("the deployment plan changed after the GitHub plan was reviewed")]
    PlanAdvanced,
    #[error("GitHub delivery {run} {outcome}. Start a new workflow run to deploy again")]
    Ended { run: NonZero<u64>, outcome: &'static str },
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

report_variants!(Report {
    Workflow(workflow::Pipeline),
    #[from(skip)]
    Plan(crate::report::Plan),
    Preview(preview::Summary),
    Drift(crate::drift::Report),
    Applied(crate::rollout::Applied),
    PartialPlan(crate::report::Plan),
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
    preview: Option<(Name, Duration)>,
    revision: Option<Commit>,
    workflow: Option<WorkflowRun>,
}

struct Prepared {
    run: Run,
    source: Commit,
    host: Host,
    definition: Definition,
    _checkout: TempDir,
}

enum Pull<'policy> {
    Unserved,
    Stage(&'policy Name, Preview),
    Retire,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn stated(name: &str) -> Option<String> { env::var(name).ok().filter(|value| !value.is_empty()) }

fn client(credential: Option<&SecretString>) -> Result<Client, DeploymentError> {
    let client = Client::hosted(Provider::Github, stated("GITHUB_API_URL").as_deref().unwrap_or("https://api.github.com"))?;
    Ok(match credential {
        Some(token) => client.authorized("Bearer", token.expose_secret())?,
        None => client,
    })
}

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
    let event = env::var("GITHUB_EVENT_NAME").ok();
    let checkout = match &action {
        Some(Action::Pipeline { no_definition, .. }) => !no_definition,
        None | Some(Action::Plan | Action::Promote | Action::Preview { .. } | Action::Drift | Action::Report) =>
            event.as_deref() != Some("pull_request") && (settings.environment.is_none() || env::var_os("GITHUB_ACTIONS").is_none()),
    };
    let reading = checkout.then(async || match Definition::load(run, host).await {
        Err(DeploymentError::Definition(error)) if matches!(*error, DefinitionError::Missing) && settings.environment.is_some() => Ok(None),
        loaded => loaded.map(Some),
    });
    let loaded = futures::future::OptionFuture::from(reading).await.transpose()?.flatten();
    let run = run.within(loaded.as_ref().and_then(|definition| definition.document().timeout));
    let config = loaded.and_then(|definition| definition.into_document().delivery).map(|github::Delivery::GitHub(config)| config);
    let policy = config.as_ref().and_then(|config| config.preview.as_ref());
    let environment = settings.environment.or_else(|| Some(config.as_ref()?.production.name().clone())).ok_or(ReconcileError::Environment)?;
    let template = settings.preview.or_else(|| policy.map(|policy| policy.environment.name().clone()));
    let preview = match (template, settings.preview_for.or_else(|| policy.map(|policy| policy.lifetime))) {
        (None, None) => None,
        (template, lifetime) => Some(template.zip(lifetime).ok_or(ReconcileError::PreviewSettings)?),
    };
    let credential = stated(TOKEN).map(SecretString::from);
    let connect = async || {
        let repository = match (settings.repository.as_deref(), config.as_ref().and_then(|config| config.repository.as_ref())) {
            (Some(repository), _) => repository.parse().map_err(|_| ReconcileError::Repository)?,
            (None, Some(repository)) => repository.clone(),
            (None, None) => {
                let (owner, name) = zirbana_code_hosts::origin(&host.root)?;
                format!("{owner}/{name}").parse::<Repository>().map_err(|_| ReconcileError::Repository)?
            }
        };
        Ok::<_, DeploymentError>(GitHub::open(client(credential.as_ref())?, &repository.owner, &repository.name).await?)
    };
    let valid = |branch: String| branch.parse::<github::Branch>().map(|branch| branch.to_string()).map_err(|_| ReconcileError::Branch(branch));
    let named = settings.branch.or_else(|| Some(config.as_ref()?.branch.as_ref()?.to_string())).map(valid).transpose()?;
    if let Some(Action::Pipeline { runner, schedule, engine_repository: stated_repository, engine_version, engine_run, .. }) = &action {
        let branch = match named {
            Some(branch) => branch,
            None => valid(run.bounded(connect).await?.default_branch().to_owned())?,
        };
        let runner = runner.as_deref().or_else(|| Some(config.as_ref()?.runner.as_ref()?.as_ref())).ok_or(ReconcileError::Runner)?;
        let schedule = schedule.as_ref().or(config.as_ref().and_then(|config| config.drift.as_ref())).map(AsRef::as_ref);
        let engine = config.as_ref().and_then(|config| config.engine.as_ref());
        let repository = stated_repository.as_ref().or_else(|| engine.map(|engine| &engine.repository)).map(ToString::to_string);
        let engine_repository = repository.as_deref().or_else(|| env!("CARGO_PKG_REPOSITORY").strip_prefix("https://github.com/")).ok_or(ReconcileError::Repository)?;
        let engine_run = engine_run.or_else(|| engine.and_then(|engine| engine.run));
        let version = (engine_run.is_some() || Version::VERSION != "0.0.0").then_some(Version::VERSION);
        let engine_version = engine_version.as_ref().or_else(|| engine.map(|engine| &engine.version)).map(AsRef::as_ref).or(version).ok_or(ReconcileError::EngineVersion)?;
        let workflow = Workflow { runner, environment: &environment, branch: &branch, preview: preview.as_ref(), schedule, engine_repository, engine_version, engine_run };
        return reply.send(&Report::Workflow(&workflow.document()));
    }
    let github = run.bounded(connect).await?;
    let branch = named.map_or_else(|| valid(github.default_branch().to_owned()), Ok)?;
    let Some(action) = run.bounded(async || triggered(action, event.as_deref(), &branch).await).await? else { return Ok(()) };
    let (revision, workflow) = match action {
        Action::Report | Action::Drift | Action::Pipeline { .. } => (None, None),
        Action::Plan | Action::Promote | Action::Preview { .. } => {
            let revision = stated(REVISION).map(|sha| github.commit(&sha)).transpose()?;
            (revision, WorkflowRun::current(revision)?)
        }
    };
    let delivery = Delivery { run, host, github, credential, scratch: TempDir::new()?, branch, environment, preview, revision, workflow };
    match action {
        Action::Plan => {
            let pull = delivery.run.bounded(async || pull_event(event.as_deref()).await).await?;
            Box::pin(delivery.plan(pull, reply)).await
        }
        Action::Preview { number } => Box::pin(delivery.reconcile(number, reply)).await,
        Action::Drift => Box::pin(delivery.watch(reply)).await,
        Action::Report => Box::pin(async { delivery.report(&delivery.trusted(None).await?).await }).await,
        Action::Promote | Action::Pipeline { .. } => Box::pin(delivery.promote(reply)).await,
    }
}

async fn triggered(action: Option<Action>, event: Option<&str>, branch: &str) -> Result<Option<Action>, DeploymentError> {
    match (action, event) {
        (Some(action), _) => Ok(Some(action)),
        (None, None | Some("workflow_dispatch")) => Ok(Some(Action::Promote)),
        (None, Some("schedule")) => Ok(Some(Action::Drift)),
        (None, Some(event @ ("pull_request" | "pull_request_target"))) => Ok(pull_event(Some(event)).await?.map(|number| Action::Preview { number })),
        (None, Some("push")) => {
            let reference = env::var("GITHUB_REF").map_err(|_| ReconcileError::Event("push".to_owned()))?;
            Ok((reference.strip_prefix("refs/heads/") == Some(branch)).then_some(Action::Promote))
        }
        (None, Some(event)) => Err(ReconcileError::Event(event.to_owned()).into()),
    }
}

async fn pull_event(event: Option<&str>) -> Result<Option<NonZero<u64>>, DeploymentError> {
    #[derive(Deserialize)]
    struct Event {
        number: NonZero<u64>,
    }
    match event {
        Some(event @ ("pull_request" | "pull_request_target")) => {
            let path = env::var_os("GITHUB_EVENT_PATH").ok_or_else(|| ReconcileError::Event(event.to_owned()))?;
            let Event { number } = read(&fs_err::tokio::read(path).await?).map_err(ReconcileError::EventPayload)?;
            Ok(Some(number))
        }
        _ => Ok(None),
    }
}

impl Delivery<'_> {
    // --- [REVISIONS]

    async fn head(&self, run: &Run) -> Result<Commit, DeploymentError> { run.bounded(async || Ok(self.github.head(&self.branch).await?)).await }

    async fn trusted(&self, production: Option<Commit>) -> Result<Prepared, DeploymentError> {
        let head = self.head(&self.run).await?;
        if production.is_some_and(|source| source != head) && self.workflow.as_ref().is_none_or(|action| action.attempt == NonZero::<u64>::MIN) {
            return Err(ReconcileError::RevisionAdvanced.into());
        }
        self.prepare(&self.run, head).await
    }

    async fn current(&self, run: &Run, trusted: Commit, preview: Preview) -> Result<(), DeploymentError> {
        let (pull, head) = tokio::join!(self.pull(run, preview.pull), self.head(run));
        let (pull, head) = crate::errors::both(pull, head)?;
        preview.require_live(Timestamp::now())?;
        (head == trusted && matches!(pull, Pull::Stage(_, latest) if latest == preview)).ok_or_else(|| ReconcileError::RevisionAdvanced.into())
    }

    async fn pull(&self, run: &Run, number: NonZero<u64>) -> Result<Pull<'_>, DeploymentError> {
        run.bounded(async || {
            let PullRequest { is_open, created, base, head, .. } = self.github.pull(number).await?;
            Ok(match (&self.preview, head.repository) {
                _ if !is_open || base.branch != self.branch => Pull::Retire,
                (Some((template, lifetime)), Some(origin)) if origin.id == self.github.id() => {
                    let expires = created.checked_add(*lifetime.as_ref()).map_err(ReconcileError::from)?;
                    if Timestamp::now() >= expires {
                        Pull::Retire
                    } else {
                        let source = self.github.commit(&head.sha)?;
                        self.revision.is_none_or(|revision| revision == source).ok_or(ReconcileError::RevisionAdvanced)?;
                        Pull::Stage(template, Preview { source, pull: number, expires })
                    }
                }
                _ => Pull::Unserved,
            })
        })
        .await
    }

    async fn checkout(&self, source: Commit) -> Result<TempDir, GitHubError> { self.github.checkout(source, self.credential.as_ref(), self.scratch.path()).await }

    async fn prepare(&self, run: &Run, source: Commit) -> Result<Prepared, DeploymentError> {
        let fetching = run.bounded(async || {
            let checkout = self.checkout(source).await?;
            let host = Host { root: checkout.path().to_owned(), path: install(checkout.path(), self.host).await?, ..self.host.clone() };
            Ok::<_, DeploymentError>((checkout, host))
        });
        let (checkout, host) = fetching.await?;
        let definition = Definition::load(run, &host).await?;
        Ok(Prepared { run: run.within(definition.document().timeout), source, host, definition, _checkout: checkout })
    }

    async fn state(&self, Prepared { run, definition, host, .. }: &Prepared) -> Result<State, DeploymentError> {
        State::read(run, definition.document(), &self.environment, host).await.map_err(|error| definition.with_source(error))
    }

    async fn recorded(&self, prepared: &Prepared, pull: Option<NonZero<u64>>, approval: Option<&Approval>) -> Result<Option<(Journal, Entry, WorkflowRun)>, DeploymentError> {
        let Some(action) = &self.workflow else { return Ok(None) };
        let approval = approval.ok_or(ReconcileError::PlanAdvanced)?;
        let journal = Journal::open(prepared, &self.environment).await?;
        let entry = journal.reviewed(&prepared.run, action, self.revision, pull, Some(approval)).await?.ok_or(ReconcileError::PlanAdvanced)?;
        Ok(Some((journal, entry, action.clone())))
    }

    // --- [RELEASES]

    async fn promote(&self, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
        let approval = Approval::received()?;
        (approval.is_some() || !Approval::requested()).ok_or(ReconcileError::PlanAdvanced)?;
        let prepared = self.trusted(self.revision).await?;
        let source = self.revision.unwrap_or(prepared.source);
        let Prepared { run, definition, host, .. } = &prepared;
        let recorded = self.recorded(&prepared, None, approval.as_ref()).await?;
        if let Some((journal, entry, action)) = &recorded
            && journal.resume(self, &prepared, entry, action).await?
        {
            return Ok(());
        }
        (prepared.source == source).ok_or(ReconcileError::RevisionAdvanced)?;
        let apply = async |publication| {
            (self.head(run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
            crate::rollback::require_delivery(run, definition.document(), &self.environment, host).await?;
            let reviewed = Reviewed::load(approval, run, definition.document(), &self.environment, host).await?;
            let proposal = Reviewed::proposal(reviewed.as_ref(), run, definition.document(), &self.environment, host, &source).await?;
            (self.head(run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
            let release = promotion(source, &proposal, publication);
            Box::pin(proposal.apply_resolved(run, Some(release))).await.map(|applied| (applied, None))
        };
        let applied = async {
            match recorded {
                Some((journal, entry, action)) => journal.execute(run, &self.github, (entry, action), async |publication, _| Box::pin(apply(Some(publication))).await, reply).await,
                None => released(Box::pin(apply(None)).await, reply),
            }
        };
        Box::pin(applied).await.map(drop).map_err(|error| definition.with_source(error).within(Some(self.environment.clone())))
    }

    async fn reconcile(&self, number: NonZero<u64>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
        let approval = Approval::received()?;
        if approval.is_none() && matches!(self.pull(&self.run, number).await?, Pull::Unserved) {
            tracing::info!(pull = number, "gets no preview, as it comes from another repository or no template is selected");
            return Ok(());
        }
        let trusted = self.trusted(None).await?;
        let Prepared { run, definition, host, .. } = &trusted;
        let recorded = match &approval {
            Some(approval) => self.recorded(&trusted, Some(number), Some(approval)).await?,
            None => None,
        };
        if let Some((journal, entry, action)) = &recorded
            && journal.resume(self, &trusted, entry, action).await?
        {
            let state = self.state(&trusted).await?;
            let Some(replacement) = entry.preview.and_then(|preview| state.ready(&entry.target, preview, entry.publication)) else { return Ok(()) };
            return self.retire_others(&trusted, &state, number, Some(replacement), reply).await;
        }
        let document = definition.document();
        let state = self.state(&trusted).await?;
        let (template, preview) = match self.pull(run, number).await? {
            Pull::Retire | Pull::Unserved if approval.is_some() => return Err(ReconcileError::RevisionAdvanced.into()),
            Pull::Unserved => return Ok(()),
            Pull::Retire => return self.retire_others(&trusted, &state, number, None, reply).await,
            Pull::Stage(..) if approval.is_none() && Approval::requested() => return Err(ReconcileError::PlanAdvanced.into()),
            Pull::Stage(template, preview) => (template, preview),
        };
        let ending = state.delivered(document, Some(self.github.id())).filter(|active| active.preview.pull == number && active.phase == preview::Phase::Removing).collect::<Vec<_>>();
        let state = match ending.first() {
            None => state,
            Some(active) if approval.is_some() => return Err(ReconcileError::Removing(active.name().clone()).into()),
            Some(_) => {
                for active in ending {
                    retired(self.retire(&trusted, &state, active, None).await?, reply)?;
                }
                self.state(&trusted).await?
            }
        };
        let (project, active) = state.stage(document, template, preview)?;
        recorded.as_ref().is_none_or(|(_, entry, _)| &entry.target == active.name() && entry.preview == Some(preview)).ok_or(ReconcileError::PlanAdvanced)?;
        let rollout = async |publication| {
            let source = run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
            let host = host.staged(source.path().to_owned());
            let reviewed = Reviewed::load(approval, run, &project, active.name(), &host).await?;
            let proposal = Reviewed::proposal(reviewed.as_ref(), run, &project, active.name(), &host, &state.subject(trusted.source, &active)).await?;
            Box::pin(state.apply(run, self, trusted.source, active, proposal, publication)).await.map(|(applied, receipt)| (applied, Some(receipt)))
        };
        let applying = async {
            match recorded {
                Some((journal, entry, action)) => journal.execute(run, &self.github, (entry, action), async |stamp, id| Box::pin(rollout(Some((stamp, id)))).await, reply).await,
                None => released(Box::pin(rollout(None)).await, reply),
            }
        };
        let Some(replacement) = Box::pin(applying).await.map_err(|error| definition.with_source(error))? else { return Ok(()) };
        self.retire_others(&trusted, &state, number, Some(&replacement), reply).await
    }

    async fn retire_others(
        &self,
        trusted: &Prepared,
        state: &State,
        number: NonZero<u64>,
        replacement: Option<&Active>,
        reply: &mut dyn Reply<crate::requests::releases::Delivery>,
    ) -> Result<(), DeploymentError> {
        let delivered = state.delivered(trusted.definition.document(), Some(self.github.id()));
        for active in delivered.filter(|active| active.preview.pull == number && replacement.is_none_or(|new| new.supersedes(active))) {
            retired(self.retire(trusted, state, active, replacement).await?, reply)?;
        }
        Ok(())
    }

    async fn retire(&self, Prepared { run, definition, host, .. }: &Prepared, state: &State, active: &Active, replacement: Option<&Active>) -> Result<Option<Applied>, DeploymentError> {
        Box::pin(state.retire(run, definition.document(), host, active, Some(self), replacement)).await
    }

    // --- [MAINTENANCE]

    async fn report(&self, trusted: &Prepared) -> Result<(), DeploymentError> { Journal::open(trusted, &self.environment).await?.flush(self, trusted).await }

    async fn watch(&self, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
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
                let pull = match active.phase {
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
            ended.await.map_err(|error| error.at(active.address()))
        });
        let ending = ending.buffer_unordered(trusted.run.parallel.get()).map(|ended| ended.and_then(|applied| retired(applied, reply)).err());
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
            let inspected = Box::pin(crate::plan::Proposal::prepare(&applied.run, applied.definition.document(), &self.environment, &crate::plan::Apps::new(), &applied.host)).await;
            let proposal = inspected.map_err(|error| applied.definition.with_source(error))?;
            let plan = proposal.report();
            let report = plan.drift.as_ref().ok_or_else(|| DeploymentError::Unplanned { name: self.environment.clone() })?;
            let summary = hosting::drift_summary(&applied.run, applied.source, report).await;
            let sent = reply.send(&Report::Drift(report));
            let incomplete = plan.is_partial() || !report.unread.is_empty();
            let compares_release = !incomplete && report.release.is_some();
            let differs = |field: &crate::drift::Field| field.is_drifted() || compares_release && field.recorded.differs(&field.declared);
            let changes = report.differences.iter().filter(|difference| difference.fields.iter().any(differs)).map(|difference| difference.address.clone()).unique();
            let drifted = NEVec::try_from_vec(changes.collect()).map(|changes| ReconcileError::Drifted { environment: self.environment.clone(), commit: applied.source, changes }.into());
            let unread = incomplete.then_some(DeploymentError::Unresolved("drift observations"));
            DeploymentError::all(sent.err().into_iter().chain(summary.err()).chain(drifted).chain(unread))
        };
        let drift = drift.await;
        DeploymentError::all(drift.err().into_iter().chain(reporting.err()).chain(failures))
    }
}

fn released(result: Result<(crate::rollout::Applied, Option<Active>), DeploymentError>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<Option<Active>, DeploymentError> {
    match result {
        Err(error) => deployed(Err(error), reply).map(|()| None),
        Ok((applied, preview)) => {
            let complete = applied.outcome.withheld.is_empty();
            deployed(Ok(applied), reply)?;
            complete.ok_or(DeploymentError::Unresolved("delivery rollout"))?;
            preview.as_ref().map_or(Ok(()), |held| reply.send(&Report::Preview(&held.summary())))?;
            Ok(preview)
        }
    }
}

fn retired(applied: Option<Applied>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
    applied.map_or(Ok(()), |applied| {
        let sent = reply.send(&Report::Removed(&applied));
        DeploymentError::all(sent.err().into_iter().chain(applied.unresolved()))
    })
}

const fn promotion(source: Commit, proposal: &crate::plan::Proposal<'_>, publication: Option<Uuid>) -> Promotion {
    let expected = match &proposal.report().scope {
        crate::report::Scope::Named { basis, .. } => *basis,
        crate::report::Scope::Local { .. } => None,
    };
    Promotion { source: Some(source), restores: None, expected, publication }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use records::{share, transfer};
