use core::future::ready;
use core::num::NonZero;
use std::env;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;
use zirbana::app::process::CronExpression;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::provider::github;
use zirbana::quantities::Duration;
use zirbana::reference::Address;
use zirbana_accounts::Provider;
use zirbana_accounts::http::Client;
use zirbana_code_hosts::{Commit, GitHub, GitHubError, PullRequest};

use self::preview::{Active, Preview, State};
use self::workflow::Workflow;
use crate::DeploymentError;
use crate::definition::packages::install;
use crate::definition::{Definition, DefinitionError};
use crate::host::{Host, Run};
use crate::plan::{Apps, Proposal, Target};
use crate::requests::Reply;
use crate::requests::releases::deployed;
use crate::retirement::Applied;
use crate::rollout::Promotion;

// --- [MODULES] -------------------------------------------------------------------------

mod preview;
pub mod workflow;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const TOKEN: &str = "GITHUB_TOKEN";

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
    #[command(about = "Promote the current production branch revision")]
    Promote,
    #[command(about = "Reconcile one pull request and its preview")]
    Preview { number: NonZero<u64> },
    #[command(about = "Observe the applied release and retire expired previews")]
    Drift,
    #[command(about = "Print the GitHub Actions workflow")]
    Pipeline {
        #[arg(long)]
        runner: Option<String>,
        #[arg(long, help = "Five-field cron schedule for drift and preview expiry")]
        schedule: Option<CronExpression>,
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
    #[error("GitHub event {0} does not select a delivery operation")]
    Event(String),
    #[error("could not read the GitHub event's payload")]
    EventPayload(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error("the selected GitHub revision changed while delivery prepared it")]
    RevisionAdvanced,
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
    #[error("the entrance of preview template {template} serves pull request {pull} until its preview ends")]
    Gateway { template: Name, pull: NonZero<u64> },
}

#[derive(Serialize, derive_more::Display)]
#[display("{_0:#}\n")]
struct Pipeline(Value);

struct Delivery<'run> {
    run: &'run Run,
    bounded: Run,
    host: &'run Host,
    github: GitHub,
    credential: Option<SecretString>,
    scratch: TempDir,
    branch: String,
    environment: Name,
    preview: Option<(Name, Duration)>,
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

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let event = env::var("GITHUB_EVENT_NAME").ok();
    let loaded = match (&action, event.as_deref()) {
        (Some(Action::Pipeline { no_definition: true, .. }), _) | (None | Some(Action::Promote | Action::Preview { .. } | Action::Drift), Some("pull_request")) => None,
        _ => match Definition::load(run, host).await {
            Err(DeploymentError::Definition(error)) if matches!(*error, DefinitionError::Missing) && settings.environment.is_some() => None,
            loaded => Some(loaded?),
        },
    };
    let bounded = run.within(loaded.as_ref().and_then(|definition| definition.document().timeout));
    let config = loaded.and_then(|definition| definition.into_document().delivery).map(|github::Delivery::GitHub(config)| config);
    let policy = config.as_ref().and_then(|config| config.preview.as_ref());
    let environment = settings.environment.or_else(|| Some(config.as_ref()?.production.name().clone())).ok_or(ReconcileError::Environment)?;
    let template = settings.preview.or_else(|| policy.map(|policy| policy.environment.name().clone()));
    let preview = match (template, settings.preview_for.or_else(|| policy.map(|policy| policy.lifetime))) {
        (None, None) => None,
        (template, lifetime) => Some(template.zip(lifetime).ok_or(ReconcileError::PreviewSettings)?),
    };
    let stated = |name| env::var(name).ok().filter(|value| !value.is_empty());
    let credential = stated(TOKEN).map(SecretString::from);
    let connect = async || {
        let repository = match (settings.repository.as_deref(), config.as_ref().and_then(|config| config.repository.as_ref())) {
            (Some(repository), _) => repository.parse().map_err(|_| ReconcileError::Repository)?,
            (None, Some(repository)) => repository.clone(),
            (None, None) => {
                let (owner, name) = zirbana_code_hosts::origin(&host.root)?;
                format!("{owner}/{name}").parse::<github::Repository>().map_err(|_| ReconcileError::Repository)?
            }
        };
        let client = Client::hosted(Provider::Github, stated("GITHUB_API_URL").as_deref().unwrap_or("https://api.github.com"))?;
        let client = match &credential {
            Some(token) => client.authorized("Bearer", token.expose_secret())?,
            None => client,
        };
        Ok::<_, DeploymentError>(GitHub::open(client, &repository.owner, &repository.name).await?)
    };
    let valid = |branch: String| branch.parse::<github::Branch>().map(|branch| branch.to_string()).map_err(|_| ReconcileError::Branch(branch));
    let named = settings.branch.or_else(|| Some(config.as_ref()?.branch.as_ref()?.to_string())).map(valid).transpose()?;
    if let Some(Action::Pipeline { runner, schedule, .. }) = &action {
        let branch = match named {
            Some(branch) => branch,
            None => valid(bounded.bounded(connect).await?.default_branch().to_owned())?,
        };
        let runner = runner.clone().or_else(|| Some(config.as_ref()?.runner.as_ref()?.to_string())).ok_or(ReconcileError::Runner)?;
        let schedule = schedule.as_ref().or(config.as_ref().and_then(|config| config.drift.as_ref())).map(AsRef::as_ref);
        let workflow = Workflow { runner: &runner, environment: &environment, branch: &branch, preview: preview.as_ref(), schedule };
        return reply.send(&Pipeline(workflow.document()));
    }
    let github = bounded.bounded(connect).await?;
    let branch = named.map_or_else(|| valid(github.default_branch().to_owned()), Ok)?;
    let Some(action) = bounded.bounded(async || triggered(action, event.as_deref(), &branch).await).await? else { return Ok(()) };
    let delivery = Delivery { run, bounded, host, github, credential, scratch: TempDir::new()?, branch, environment, preview };
    match action {
        Action::Preview { number } => Box::pin(delivery.reconcile(number, reply)).await,
        Action::Drift => delivery.watch(reply).await,
        Action::Promote | Action::Pipeline { .. } => Box::pin(delivery.promote(reply)).await,
    }
}

async fn triggered(action: Option<Action>, event: Option<&str>, branch: &str) -> Result<Option<Action>, DeploymentError> {
    match (action, event) {
        (Some(action), _) => Ok(Some(action)),
        (None, None | Some("workflow_dispatch")) => Ok(Some(Action::Promote)),
        (None, Some("schedule")) => Ok(Some(Action::Drift)),
        (None, Some(event @ ("pull_request" | "pull_request_target"))) => {
            #[derive(Deserialize)]
            struct Event {
                number: NonZero<u64>,
            }
            let path = env::var_os("GITHUB_EVENT_PATH").ok_or_else(|| ReconcileError::Event(event.to_owned()))?;
            let Event { number } = read(&fs_err::tokio::read(path).await?).map_err(ReconcileError::EventPayload)?;
            Ok(Some(Action::Preview { number }))
        }
        (None, Some("push")) => {
            let reference = env::var("GITHUB_REF").map_err(|_| ReconcileError::Event("push".to_owned()))?;
            Ok((reference.strip_prefix("refs/heads/") == Some(branch)).then_some(Action::Promote))
        }
        (None, Some(event)) => Err(ReconcileError::Event(event.to_owned()).into()),
    }
}

impl Delivery<'_> {
    // --- [REVISIONS]

    async fn head(&self, run: &Run) -> Result<Commit, DeploymentError> { run.bounded(async || Ok(self.github.head(&self.branch).await?)).await }

    async fn pull(&self, run: &Run, number: NonZero<u64>, now: Timestamp) -> Result<Pull<'_>, DeploymentError> {
        run.bounded(async || {
            let PullRequest { is_open, created, base, head, .. } = self.github.pull(number).await?;
            Ok(match (&self.preview, head.repository) {
                _ if !is_open || base.branch != self.branch => Pull::Retire,
                (Some((template, lifetime)), Some(origin)) if origin.id == self.github.id() => {
                    let expires = created.checked_add(*lifetime.as_ref()).map_err(ReconcileError::from)?;
                    if now < expires { Pull::Stage(template, Preview { source: self.github.commit(&head.sha)?, pull: number, expires }) } else { Pull::Retire }
                }
                _ => Pull::Unserved,
            })
        })
        .await
    }

    async fn checkout(&self, source: Commit) -> Result<TempDir, GitHubError> { self.github.checkout(source, self.credential.as_ref(), self.scratch.path()).await }

    async fn prepare(&self, source: Commit) -> Result<Prepared, DeploymentError> {
        let fetching = self.run.bounded(async || {
            let checkout = self.checkout(source).await?;
            let host = Host { root: checkout.path().to_owned(), path: install(checkout.path(), self.host).await?, ..self.host.clone() };
            Ok::<_, DeploymentError>((checkout, host))
        });
        let (checkout, host) = fetching.await?;
        let definition = Definition::load(self.run, &host).await?;
        Ok(Prepared { run: self.run.within(definition.document().timeout), source, host, definition, _checkout: checkout })
    }

    async fn state(&self, Prepared { run, definition, host, .. }: &Prepared) -> Result<State, DeploymentError> {
        let read = run.bounded(async || Box::pin(State::read(run, definition.document(), &self.environment, host, self.github.id())).await);
        read.await.map_err(|error| definition.with_source(error))
    }

    // --- [RELEASES]

    async fn promote(&self, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let source = self.head(&self.bounded).await?;
        let Prepared { run, definition, host, .. } = &self.prepare(source).await?;
        (self.head(run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
        let applied = async {
            let proposal = Proposal::prepare(run, definition.document(), &self.environment, &Apps::new(), host).await?;
            deployed(Box::pin(proposal.apply(run, Some(Promotion { source: Some(source), restores: None, .. }))).await, reply)
        };
        Box::pin(applied).await.map_err(|error| definition.with_source(error).within(Some(self.environment.clone())))
    }

    async fn reconcile(&self, number: NonZero<u64>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        if matches!(self.pull(&self.bounded, number, Timestamp::now()).await?, Pull::Unserved) {
            tracing::info!(pull = number, "gets no preview, as it comes from another repository or no template is selected");
            return Ok(());
        }
        let trusted = self.prepare(self.head(&self.bounded).await?).await?;
        let mut state = self.state(&trusted).await?;
        let Prepared { run, definition, host, .. } = &trusted;
        let pull = self.pull(run, number, Timestamp::now()).await?;
        let is_served = |active: &Active| !active.is_ending && matches!(&pull, Pull::Stage(template, _) if active.template == **template);
        if let Some(active) = state.previews.get(&number).filter(|active| !is_served(active)) {
            retired(self.retire(&trusted, &state, active).await?, reply)?;
            state.previews.remove(&number);
        }
        let Pull::Stage(template, preview) = pull else { return Ok(()) };
        let source = run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
        let host = Host { root: source.path().to_owned(), ..host.clone() };
        let applied = Box::pin(state.apply(run, definition.document(), &self.environment, &host, template, preview)).await;
        deployed(applied, reply).map_err(|error| definition.with_source(error))
    }

    async fn retire(&self, Prepared { run, definition, host, .. }: &Prepared, state: &State, active: &Active) -> Result<Option<Applied>, DeploymentError> {
        Box::pin(state.retire(run, definition.document(), host, active)).await
    }

    async fn watch(&self, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let trusted = self.prepare(self.head(&self.bounded).await?).await?;
        let (state, now) = (self.state(&trusted).await?, Timestamp::now());
        let orphaned = trusted.run.bounded(async || state.orphaned(trusted.definition.document(), self.github.id()).await).await?;
        let orphans = orphaned.iter().flat_map(|left| left.previews.values().map(move |active| (left, active, true)));
        let ending = stream::iter(state.previews.values().map(|active| (&state, active, false)).chain(orphans)).map(async |(held, active, is_orphaned)| {
            let ended = async {
                let is_over = is_orphaned || active.is_ending || active.preview.expires <= now || matches!(self.pull(&trusted.run, active.preview.pull, now).await?, Pull::Retire);
                if is_over { self.retire(&trusted, held, active).await } else { Ok(None) }
            };
            ended.await.map_err(|error| error.at(active.address()))
        });
        let ending = ending.buffer_unordered(trusted.run.parallel.get()).map(|ended| ended.and_then(|applied| retired(applied, reply)).err());
        let failures = ending.filter_map(ready).collect::<Vec<_>>().await;
        let drift = async {
            let source = trusted.run.bounded(async || state.source(&self.environment).await).await?;
            let applied = match source {
                Some(source) if source != trusted.source => self.prepare(source).await?,
                Some(_) => trusted,
                None => {
                    tracing::info!(environment = %self.environment, branch = %self.branch, "no release from GitHub is applied. The plan compares with the head of the branch");
                    trusted
                }
            };
            let inspected = crate::plan::inspect(&applied.run, applied.definition.document(), &Target::Named(self.environment.clone()), &Apps::new(), &applied.host, false).await;
            let plan = inspected.map_err(|error| applied.definition.with_source(error))?;
            reply.send_partial(plan, |plan| {
                let changes = plan.changes.iter().flat_map(|graph| graph.changes()).map(|change| change.address.clone()).collect();
                match NEVec::try_from_vec(changes) {
                    _ if plan.is_partial() => Some(DeploymentError::PartialPlan(Box::new(plan))),
                    changes => changes.map(|changes| ReconcileError::Drifted { environment: self.environment.clone(), commit: applied.source, changes }.into()),
                }
            })
        };
        let drift = drift.await;
        DeploymentError::all(drift.err().into_iter().chain(failures))
    }
}

fn retired(applied: Option<Applied>, reply: &mut dyn Reply) -> Result<(), DeploymentError> { applied.map_or(Ok(()), |applied| reply.send_partial(applied, Applied::unresolved)) }
