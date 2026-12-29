use core::{future::ready, num::NonZero};
use std::{borrow::Cow, env};

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::Deserialize;
use tempfile::TempDir;
use uuid::Uuid;
use zirbana::project::Version;
use zirbana::provider::github::{self, CronExpression, ReleaseVersion, Repository};
use zirbana::{names::Name, quantities::Duration, reference::Address};
use zirbana_code_hosts::actions::{Context, Event};
use zirbana_code_hosts::{Commit, GitHub, GitHubError, PullRequest};
use zirbana_state::{Claim, Value};

use self::hosting::{Approval, Reviewed};
use self::preview::{Active, Preview, State};
use self::records::{Entry, Journal};
use self::workflow::Pipeline;
use crate::DeploymentError;
use crate::accounts::credentials::{DOPPLER_TOKEN, Secret};
use crate::definition::{Definition, EvaluationError, Language, Source, install};
use crate::host::{Host, Run};
use crate::releases::Promotion;
use crate::requests::releases::deployed;
use crate::requests::{Reply, report_variants};
use crate::retirement::Applied;

// --- [MODULES] -------------------------------------------------------------------------

mod hosting;
pub mod preview;
mod records;
mod workflow;

// --- [VALUES] --------------------------------------------------------------------------

const TOKEN: &str = "GITHUB_TOKEN";
const PLAN_BASIS: &str = "ZIRBANA_DELIVERY_PLAN_BASIS";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_ENVIRONMENT")]
    pub environment: Option<Name>,
    #[arg(long, global = true, help = "Repository as owner/name, that of the Actions job or this checkout when omitted")]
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
    #[schemars(with = "std::collections::BTreeMap<String, serde_json::Value>")]
    Workflow(zirbana_code_hosts::actions::workflow::Workflow),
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

enum Pull<'policy> {
    Unserved,
    Stage(&'policy Name, Preview),
    Retire,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn credential() -> Option<SecretString> { env::var(TOKEN).ok().filter(|token| !token.is_empty()).map(SecretString::from) }

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
    let job = run.bounded(async || Ok::<_, DeploymentError>(Context::current().await?)).await?;
    let event = job.as_ref().map(|job| &job.event);
    let checkout = match &action {
        Some(Action::Pipeline { no_definition, .. }) => !no_definition,
        None | Some(Action::Plan | Action::Promote | Action::Preview { .. } | Action::Drift | Action::Report) => match event {
            None => true,
            Some(Event::PullRequest { .. }) => false,
            Some(Event::Push { .. } | Event::PullRequestTarget { .. } | Event::Schedule | Event::WorkflowDispatch | Event::Other(_)) => settings.environment.is_none(),
        },
    };
    let reading = checkout.then(async || match Definition::load(run, host).await {
        Err(DeploymentError::Definition(error)) if matches!(*error, EvaluationError::Missing) && settings.environment.is_some() => Ok(None),
        loaded => loaded.map(Some),
    });
    let loaded = futures::future::OptionFuture::from(reading).await.transpose()?.flatten();
    let run = run.within(loaded.as_ref().and_then(|definition| definition.document().timeout));
    let document = loaded.map(Definition::into_document);
    let config = document.as_ref().and_then(|document| document.delivery.as_ref()).map(|github::Delivery::GitHub(config)| config);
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
        let repository = match (settings.repository.as_deref(), &job, config.as_ref().and_then(|config| config.repository.as_ref())) {
            (Some(repository), ..) => repository.parse().map_err(|_| ReconcileError::Repository)?,
            (None, Some(job), _) => return Ok(GitHub::by_id(client, job.commit.repository).await?),
            (None, None, Some(repository)) => repository.clone(),
            (None, None, None) => {
                let (owner, name) = zirbana_code_hosts::origin(&host.root)?;
                format!("{owner}/{name}").parse::<Repository>().map_err(|_| ReconcileError::Repository)?
            }
        };
        Ok::<_, DeploymentError>(GitHub::open(client, &repository.owner, &repository.name).await?)
    };
    let valid = |branch: String| branch.parse::<github::Branch>().map(|branch| branch.to_string()).map_err(|_| ReconcileError::Branch(branch));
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
        let evaluator = language.evaluator();
        let archives = policy.and_then(|policy| document.as_ref()?.environment(policy.data.as_ref()?.name())?.backup.as_ref()).map(|backup| Secret::from(&backup.store));
        let archives = archives.iter().flat_map(Secret::variables).map(Cow::into_owned).collect();
        let pipeline = Pipeline { archives, runner, environment: &environment, branch: &branch, preview: preview.as_ref(), schedule, engine_repository, engine_version, engine_run, evaluator };
        return reply.send(&Report::Workflow(&pipeline.workflow()));
    }
    let github = run.bounded(connect).await?;
    let branch = named.map_or_else(|| valid(github.default_branch().to_owned()), Ok)?;
    let Some(action) = action.map_or_else(|| triggered(event, &branch), |action| Ok(Some(action)))? else { return Ok(()) };
    let is_recorded = matches!(action, Action::Plan) || Approval::requested();
    let recorded = job.clone().filter(|job| is_recorded && job.commit.repository == github.id());
    let delivery = Delivery { run, host, github, credential, scratch: TempDir::new()?, branch, environment, preview, job, recorded };
    match action {
        Action::Plan => Box::pin(delivery.plan(reply)).await,
        Action::Preview { number } => Box::pin(delivery.reconcile(number, reply)).await,
        Action::Drift => Box::pin(delivery.watch(reply)).await,
        Action::Report => Box::pin(async { delivery.report(&delivery.trusted(None).await?).await }).await,
        Action::Promote | Action::Pipeline { .. } => Box::pin(delivery.promote(reply)).await,
    }
}

fn triggered(event: Option<&Event>, branch: &str) -> Result<Option<Action>, ReconcileError> {
    match event {
        None | Some(Event::WorkflowDispatch) => Ok(Some(Action::Promote)),
        Some(Event::Schedule) => Ok(Some(Action::Drift)),
        Some(Event::PullRequest { number } | Event::PullRequestTarget { number }) => Ok(Some(Action::Preview { number: *number })),
        Some(Event::Push { branch: pushed }) => Ok((pushed.as_deref() == Some(branch)).then_some(Action::Promote)),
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
                        self.recorded.as_ref().is_none_or(|job| job.commit == source).ok_or(ReconcileError::RevisionAdvanced)?;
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
            let host = Host { root: checkout.path().to_owned(), definition: Source::Project, ..self.host.clone() };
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
        let entry = journal.reviewed(&prepared.run, job, pull, Some(approval)).await?.ok_or(ReconcileError::PlanAdvanced)?;
        Ok(Some((journal, entry)))
    }

    // --- [RELEASES]

    async fn promote(&self, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<(), DeploymentError> {
        let approval = Approval::received()?;
        (approval.is_some() || !Approval::requested()).ok_or(ReconcileError::PlanAdvanced)?;
        let prepared = self.trusted(self.recorded.as_ref()).await?;
        let source = self.recorded.as_ref().map_or(prepared.source, |job| job.commit);
        let Prepared { run, definition, host, .. } = &prepared;
        let approved = self.approved(&prepared, None, approval.as_ref()).await?;
        if let Some((journal, entry)) = &approved
            && journal.resume(self, &prepared, entry).await?
        {
            return Ok(());
        }
        (prepared.source == source).ok_or(ReconcileError::RevisionAdvanced)?;
        let apply = async |publication| {
            (self.head(run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
            crate::releases::rollback::require_delivery(run, definition.document(), &self.environment, host).await?;
            let reviewed = Reviewed::load(approval, run, definition.document(), &self.environment, host).await?;
            let proposal = Reviewed::proposal(reviewed.as_ref(), run, definition.document(), &self.environment, host, (&source, None)).await?;
            (self.head(run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
            let release = promotion(source, &proposal, publication);
            Box::pin(proposal.apply_resolved(run, Some(release))).await.map(|applied| (applied, None))
        };
        let applied = async {
            match approved {
                Some((journal, entry)) => journal.execute(run, &self.github, entry, async |publication, _| Box::pin(apply(Some(publication))).await, reply).await,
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
        let approved = self.approved(&trusted, Some(number), approval.as_ref()).await?;
        if let Some((journal, entry)) = &approved
            && journal.resume(self, &trusted, entry).await?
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
        let ending = state.delivered(document, Some(self.github.id())).filter(|active| active.preview.pull == number && active.phase() == preview::Phase::Removing).collect::<Vec<_>>();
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
        let ((project, active), original) = (state.stage(document, template, preview)?, state.original(document, template));
        approved.as_ref().is_none_or(|(_, entry)| &entry.target == active.name() && entry.preview == Some(preview)).ok_or(ReconcileError::PlanAdvanced)?;
        let rollout = async |publication| {
            let source = run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
            let host = host.staged(source.path().to_owned());
            let reviewed = Reviewed::load(approval, run, &project, active.name(), &host).await?;
            let proposal = Reviewed::proposal(reviewed.as_ref(), run, &project, active.name(), &host, (&state.subject(trusted.source, &active), original)).await?;
            Box::pin(state.apply(run, self, trusted.source, active, proposal, publication)).await.map(|(applied, receipt)| (applied, Some(receipt)))
        };
        let applying = async {
            match approved {
                Some((journal, entry)) => journal.execute(run, &self.github, entry, async |stamp, id| Box::pin(rollout(Some((stamp, id)))).await, reply).await,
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
            let inspected = Box::pin(crate::plan::Proposal::prepare(&applied.run, applied.definition.document(), &self.environment, &crate::definition::target::Apps::new(), &applied.host)).await;
            let proposal = inspected.map_err(|error| applied.definition.with_source(error))?;
            let plan = proposal.report();
            let report = plan.drift.as_ref().ok_or_else(|| DeploymentError::Unplanned { name: self.environment.clone() })?;
            let summary = self.summarize(&applied.run, &hosting::drift_summary(applied.source, report)).await;
            let sent = reply.send(&Report::Drift(report));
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

fn released(result: Result<(crate::releases::Applied, Option<Active>), DeploymentError>, reply: &mut dyn Reply<crate::requests::releases::Delivery>) -> Result<Option<Active>, DeploymentError> {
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

async fn with_claim<A: zirbana_state::Address, V: Value, T>(claim: Claim<A, V>, work: impl AsyncFnOnce(&Claim<A, V>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let worked = Box::pin(work(&claim)).await;
    DeploymentError::cleaned(worked, claim.release().await.map_err(Into::into))
}

const fn promotion(source: Commit, proposal: &crate::plan::Proposal<'_>, publication: Option<Uuid>) -> Promotion {
    let expected = match &proposal.report().scope {
        crate::plan::report::Scope::Named { basis, .. } => *basis,
        crate::plan::report::Scope::Local { .. } => None,
    };
    Promotion { source: Some(source), restores: None, expected, publication }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use records::{share, transfer};
