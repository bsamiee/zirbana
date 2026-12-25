use core::num::NonZero;
use std::env;
use std::ffi::OsString;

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
use crate::definition::packages::{Installed, install};
use crate::definition::{Definition, DefinitionError};
use crate::host::{Host, Run};
use crate::plan::{Apps, Proposal, Target};
use crate::requests::Reply;
use crate::requests::releases::deployed;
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
pub enum ReconcileError {
    #[error(transparent)]
    GitHub(#[from] GitHubError),
    #[error("GitHub branch name {0} is invalid")]
    Branch(String),
    #[error("GitHub did not provide a merge commit for pull request {0}")]
    MissingMerge(NonZero<u64>),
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
    #[error("the checkout read backend {actual}, expected {expected}")]
    CheckoutBackend { expected: Name, actual: Name },
    #[error("a preview template and lifetime must be provided together")]
    PreviewSettings,
    #[error("the preview environment {0} conflicts with an existing declaration")]
    Conflict(Name),
    #[error("preview template {0} requires existing hosts, project-scoped storage and container workloads")]
    Template(Name),
    #[error("the preview expired at {0}")]
    Expired(Timestamp),
    #[error("the preview expiry exceeds the timestamp range")]
    Expiry(#[from] jiff::Error),
    #[error("preview {0} changed after it was observed")]
    Changed(NonZero<u64>),
    #[error("preview gateway for template {template} already serves pull request {pull}")]
    Gateway { template: Name, pull: NonZero<u64> },
    #[error("could not read the retained preview definition")]
    Declaration(#[source] serde_path_to_error::Error<serde_json::Error>),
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
    document: Value,
    _checkout: TempDir,
    _packages: Installed,
}

enum Pull {
    OtherBranch,
    OpenWithoutPreview,
    Stage(Preview),
    Retire(Result<Option<Commit>, DeploymentError>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn deliver(run: &Run, host: &Host, settings: Settings, action: Option<Action>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    let loaded = match action {
        Some(Action::Pipeline { no_definition: true, .. }) => None,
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
    let valid = |branch: String| github::valid_branch(&branch).then_some(branch.clone()).ok_or(ReconcileError::Branch(branch));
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
    let Some(action) = bounded.bounded(async || triggered(action, &branch).await).await? else { return Ok(()) };
    let delivery = Delivery { run, bounded, host, github, credential, scratch: TempDir::new()?, branch, environment, preview };
    match action {
        Action::Preview { number } => Box::pin(delivery.reconcile(number, reply)).await,
        Action::Drift => delivery.watch(reply).await,
        Action::Promote | Action::Pipeline { .. } => Box::pin(delivery.promote(delivery.head(&delivery.bounded).await?, None, reply)).await,
    }
}

async fn triggered(action: Option<Action>, branch: &str) -> Result<Option<Action>, DeploymentError> {
    let event = env::var("GITHUB_EVENT_NAME").ok();
    match (action, event.as_deref()) {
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

    async fn pull(&self, run: &Run, number: NonZero<u64>, previews: Option<Duration>, now: Timestamp) -> Result<Pull, DeploymentError> {
        run.bounded(async || {
            let PullRequest { merged, is_open, merge, created, base, head } = self.github.pull(number).await?;
            if !is_open {
                let promotion = async {
                    let commit = (merged && base.branch == self.branch).then(|| merge.ok_or(ReconcileError::MissingMerge(number))).transpose()?;
                    let promoted = commit.map(|commit| self.github.commit(&commit)).transpose()?;
                    Ok(if promoted.is_some() && Some(self.github.head(&self.branch).await?) == promoted { promoted } else { None })
                };
                return Ok(Pull::Retire(promotion.await));
            }
            match (previews, head.repository) {
                _ if base.branch != self.branch => Ok(Pull::OtherBranch),
                (Some(lifetime), Some(origin)) if origin.id == self.github.id() => {
                    let expires = created.checked_add(*lifetime.as_ref()).map_err(ReconcileError::from)?;
                    if now < expires { Ok(Pull::Stage(Preview { source: self.github.commit(&head.sha)?, pull: number, expires })) } else { Ok(Pull::Retire(Ok(None))) }
                }
                _ => Ok(Pull::OpenWithoutPreview),
            }
        })
        .await
    }

    async fn checkout(&self, source: Commit) -> Result<TempDir, GitHubError> { self.github.checkout(source, self.credential.as_ref(), self.scratch.path()).await }

    async fn prepare(&self, source: Commit, held: Option<Prepared>) -> Result<Prepared, DeploymentError> {
        if let Some(prepared) = held.filter(|prepared| prepared.source == source) {
            return Ok(prepared);
        }
        let fetching = self.run.bounded(async || {
            let checkout = self.checkout(source).await?;
            let packages = install(checkout.path(), self.host).await?;
            let host = Host { root: checkout.path().to_owned(), path: OsString::clone(&packages.path), ..self.host.clone() };
            Ok::<_, DeploymentError>((checkout, host, packages))
        });
        let (checkout, host, packages) = fetching.await?;
        let definition = Definition::load(self.run, &host).await?;
        let document = definition.value()?;
        Ok(Prepared { run: self.run.within(definition.document().timeout), source, host, definition, document, _checkout: checkout, _packages: packages })
    }

    async fn state(&self, prepared: &Prepared) -> Result<State, DeploymentError> {
        let Prepared { run, definition, host, .. } = prepared;
        let read = run.bounded(async || Box::pin(State::read(run, definition.document(), &self.environment, host, self.github.id())).await);
        read.await.map_err(|error| definition.with_source(error))
    }

    // --- [RELEASES]

    async fn promote(&self, source: Commit, held: Option<Prepared>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let prepared = self.prepare(source, held).await?;
        let state = self.state(&prepared).await?;
        (self.head(&prepared.run).await? == source).ok_or(ReconcileError::RevisionAdvanced)?;
        let applied = async {
            let proposal = Proposal::prepare(&prepared.run, prepared.definition.document(), &self.environment, &Apps::new(), &prepared.host).await?;
            deployed(Box::pin(proposal.apply(&prepared.run, Some(Promotion { source: Some(source), expected: Some(state.basis) }))).await, reply)
        };
        Box::pin(applied).await.map_err(|error| prepared.definition.with_source(error))
    }

    async fn reconcile(&self, number: NonZero<u64>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let (run, lifetime) = (&self.bounded, self.preview.as_ref().map(|(_, lifetime)| *lifetime));
        match (self.pull(run, number, lifetime, Timestamp::now()).await?, &self.preview) {
            (Pull::Stage(preview), Some((template, _))) => {
                let production = self.head(run).await?;
                let trusted = self.prepare(production, None).await?;
                let observed = self.state(&trusted).await?;
                let source = trusted.run.bounded(async || Ok::<_, DeploymentError>(self.checkout(preview.source).await?)).await?;
                let current = self.pull(&trusted.run, number, lifetime, Timestamp::now()).await?;
                let is_same = matches!(current, Pull::Stage(current) if current == preview) && self.head(&trusted.run).await? == production;
                is_same.ok_or(ReconcileError::RevisionAdvanced)?;
                let host = Host { root: source.path().to_owned(), ..trusted.host };
                let staged = Active { template: template.clone(), preview, declaration: trusted.document };
                deployed(Ok(Box::pin(observed.apply(&trusted.run, trusted.definition.into_document(), &self.environment, &host, staged)).await?), reply)
            }
            (Pull::OtherBranch | Pull::OpenWithoutPreview | Pull::Stage(_), _) => Ok(()),
            (Pull::Retire(promotion), _) => {
                let mut trusted = None;
                let retiring = async {
                    let prepared = trusted.insert(self.prepare(self.head(run).await?, None).await?);
                    let state = self.state(prepared).await?;
                    match state.previews.get(&number) {
                        Some(active) => self.retire(prepared, &state, active, reply).await,
                        None => Ok(()),
                    }
                };
                let retired = retiring.await;
                let promoted = match promotion {
                    Ok(Some(source)) => Box::pin(self.promote(source, trusted, reply)).await,
                    Ok(None) => Ok(()),
                    Err(error) => Err(error),
                };
                DeploymentError::all([promoted, retired].into_iter().filter_map(Result::err))
            }
        }
    }

    async fn retire(&self, trusted: &Prepared, state: &State, active: &Active, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        match Box::pin(state.retire(&trusted.run, trusted.definition.document(), &self.environment, &trusted.host, active)).await? {
            Some(applied) => reply.send_partial(applied, crate::retirement::Applied::unresolved),
            None => Ok(()),
        }
    }

    async fn watch(&self, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let trusted = self.prepare(self.head(&self.bounded).await?, None).await?;
        let (state, now) = (self.state(&trusted).await?, Timestamp::now());
        let mut failures = Vec::new();
        for active in state.previews.values() {
            let expiry = async {
                let is_over = active.preview.expires <= now || matches!(self.pull(&trusted.run, active.preview.pull, None, now).await?, Pull::Retire(_) | Pull::OtherBranch);
                if is_over { self.retire(&trusted, &state, active, reply).await } else { Ok(()) }
            };
            failures.extend(expiry.await.err());
        }
        let drift = async {
            let applied = match state.applied {
                Some(source) => self.prepare(source, Some(trusted)).await?,
                None => {
                    tracing::info!(environment = %self.environment, branch = %self.branch, "no release from GitHub is applied. The plan compares with the head of the branch");
                    trusted
                }
            };
            let (document, actual) = (applied.definition.document(), &applied.definition.document().backend);
            (*actual == state.backend).ok_or_else(|| ReconcileError::CheckoutBackend { expected: state.backend.clone(), actual: actual.clone() })?;
            let inspected = crate::plan::inspect(&applied.run, document, &Target::Named(self.environment.clone()), &Apps::new(), &applied.host, false).await;
            let plan = inspected.map_err(|error| applied.definition.with_source(error))?;
            reply.send_partial(plan, |plan| {
                let changes = plan.changes.iter().flat_map(|graph| graph.changes()).map(|change| change.address.clone()).collect();
                let drifted = NEVec::try_from_vec(changes).map(|changes| ReconcileError::Drifted { environment: self.environment.clone(), commit: applied.source, changes }.into());
                drifted.into_iter().chain(plan.partial().then(|| DeploymentError::PartialPlan(Box::new(plan))))
            })
        };
        let drift = drift.await;
        DeploymentError::all(drift.err().into_iter().chain(failures))
    }
}
