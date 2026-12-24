use core::fmt;
use core::num::NonZero;
use std::env;
use std::ffi::OsString;

use jiff::Timestamp;
use schemars::JsonSchema;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;
use zirbana::app::process::CronExpression;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana_accounts::Provider;
use zirbana_accounts::http::Client;
use zirbana_state::environment::ClaimStore;
use zirbana_state::journal::ReleaseSource;

use self::errors::DeliveryError;
use self::github::{GitHub, GitHubError, Pull, github_origin};
use self::preview::{ActivePreview, State, apply_preview, retire_preview};
use self::triggers::{TOKEN, Trigger};
use self::workflow::Workflow;
use crate::DeploymentError;
use crate::definition::packages::{Installed, install};
use crate::definition::{Definition, DefinitionError};
use crate::host::{Host, Run};
use crate::plan::{Proposal, Target};
use crate::rollout::{ApplyReport, Promotion};

mod checkout;
pub(crate) mod errors;
pub(crate) mod github;
pub(crate) mod preview;
pub(crate) mod triggers;
pub mod workflow;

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

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Report {
    Pipeline(Value),
    Plan(Box<crate::report::Plan>),
    Applied(ApplyReport),
    Removed(Box<crate::retirement::Applied>),
}

impl Report {
    fn into_failure(self) -> Option<DeploymentError> {
        match self {
            Self::Applied(report) => report.into_failure(),
            Self::Plan(plan) => plan.partial().then(|| DeploymentError::PartialPlan(plan)),
            Self::Pipeline(_) | Self::Removed(_) => None,
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pipeline(workflow) => writeln!(out, "{workflow:#}"),
            Self::Plan(plan) => write!(out, "{plan}"),
            Self::Applied(applied) => write!(out, "{applied}"),
            Self::Removed(removed) => write!(out, "{removed}"),
        }
    }
}

struct Checkout<'delivery> {
    run: &'delivery Run,
    github: &'delivery GitHub,
    host: &'delivery Host,
    credential: Option<&'delivery SecretString>,
    scratch: TempDir,
}

struct Prepared {
    run: Run,
    source: ReleaseSource,
    host: Host,
    definition: Definition,
    document: Value,
    _checkout: TempDir,
    _packages: Installed,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub async fn deliver(run: &Run, host: &Host, mut settings: Settings, mut action: Option<Action>, mut emit: impl FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let loaded = match action {
        Some(Action::Pipeline { no_definition: true, .. }) => None,
        _ => match Definition::load(run, host).await {
            Err(DeploymentError::Definition(error)) if matches!(*error, DefinitionError::Missing) && settings.environment.is_some() => None,
            loaded => Some(loaded?),
        },
    };
    let bounded = &run.within(loaded.as_ref().and_then(|definition| definition.document().timeout));
    let mut declared_repository = None;
    if let Some(zirbana::provider::github::Delivery::GitHub(config)) = loaded.and_then(|definition| definition.into_document().delivery) {
        settings.environment = settings.environment.or_else(|| Some(config.production.name().clone()));
        declared_repository = config.repository;
        settings.branch = settings.branch.or(config.branch);
        let (preview, lifetime) = config.preview.map_or((None, None), |preview| (Some(preview.environment.name().clone()), Some(preview.lifetime)));
        settings.preview = settings.preview.or(preview);
        settings.preview_for = settings.preview_for.or(lifetime);
        if let Some(Action::Pipeline { runner, schedule, .. }) = &mut action {
            *runner = runner.take().or(config.runner);
            *schedule = schedule.take().or(config.drift);
        }
    }
    let environment = settings.environment.as_ref().ok_or(DeliveryError::Environment)?;
    let preview = match (&settings.preview, settings.preview_for) {
        (Some(template), Some(lifetime)) => Some((template, lifetime)),
        (None, None) => None,
        _ => return Err(DeliveryError::PreviewSettings.into()),
    };
    let pipeline = |runner: Option<&str>, schedule: Option<&CronExpression>, branch: &str| {
        let runner = runner.ok_or(DeliveryError::Runner)?;
        Ok::<_, DeploymentError>(Report::Pipeline(Workflow { runner, environment, branch, preview, schedule: schedule.map(AsRef::as_ref) }.document()))
    };
    if let (Some(Action::Pipeline { runner, schedule, .. }), Some(branch)) = (&action, &settings.branch) {
        return emit(&pipeline(runner.as_deref(), schedule.as_ref(), branch)?);
    }
    let stated = |name| env::var(name).ok().filter(|value| !value.is_empty());
    let token = stated(TOKEN).map(SecretString::from);
    let endpoint = stated("GITHUB_API_URL");
    let client = Client::hosted(Provider::Github, endpoint.as_deref().unwrap_or("https://api.github.com")).map_err(GitHubError::from)?;
    let client = match &token {
        Some(token) => client.authorized("Bearer", token.expose_secret()).map_err(GitHubError::from)?,
        None => client,
    };
    let repository = match (settings.repository.as_deref(), declared_repository) {
        (Some(repository), _) => repository.parse().map_err(|_| DeliveryError::Repository)?,
        (None, Some(repository)) => repository,
        (None, None) => github_origin(&host.root)?,
    };
    let github = bounded.bounded(async || GitHub::open(client, &repository.owner, &repository.name).await.map_err(DeploymentError::from)).await?;
    let branch = github.branch(settings.branch.as_deref())?;
    if let Some(Action::Pipeline { runner, schedule, .. }) = &action {
        return emit(&pipeline(runner.as_deref(), schedule.as_ref(), branch)?);
    }
    let trigger = bounded.bounded(async || triggers::select(action, branch).await).await?;
    let checkout = Checkout { run, github: &github, host, credential: token.as_ref(), scratch: TempDir::new()? };
    match trigger {
        Trigger::Branch => {
            let source = checkout.head(bounded, branch).await?;
            Box::pin(promote(&checkout, branch, environment, source, None, &mut emit)).await
        }
        Trigger::ChangeRequest(number) => Box::pin(reconcile_preview(bounded, &checkout, branch, environment, number, preview, &mut emit)).await,
        Trigger::Drift => watch(bounded, &checkout, branch, environment, &mut emit).await,
        Trigger::Ignored => Ok(()),
    }
}

// --- [RELEASES]

async fn promote(
    checkout: &Checkout<'_>,
    branch: &str,
    environment: &Name,
    source: ReleaseSource,
    prepared: Option<Prepared>,
    emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let prepared = checkout.reuse_or_prepare(source, prepared).await?;
    let run = &prepared.run;
    let state = prepared.state(environment, checkout.github.id()).await?;
    (checkout.head(run, branch).await? == source).ok_or(DeliveryError::RevisionAdvanced)?;
    let applied = async {
        let proposal = Proposal::prepare(run, prepared.definition.document(), environment, &prepared.host).await?;
        report(Box::pin(proposal.apply(run, Some(Promotion { source, expected: Some(state.basis) }))).await, emit)
    };
    Box::pin(applied).await.map_err(|error| prepared.definition.with_source(error))
}

async fn reconcile_preview(
    run: &Run,
    checkout: &Checkout<'_>,
    branch: &str,
    environment: &Name,
    number: NonZero<u64>,
    configured: Option<(&Name, Duration)>,
    emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let github = checkout.github;
    let lifetime = configured.map(|(_, lifetime)| lifetime);
    match checkout.pull(run, branch, number, lifetime, Timestamp::now()).await? {
        Pull::OtherBranch | Pull::OpenWithoutPreview => Ok(()),
        Pull::Stage(preview) => {
            let Some((template, _)) = configured else { return Ok(()) };
            let production = checkout.head(run, branch).await?;
            let trusted = checkout.prepare(production).await?;
            let reviewed = &trusted.run;
            let observed = trusted.state(environment, github.id()).await?;
            let source = reviewed.bounded(async || github.checkout(preview.source, checkout.credential, checkout.scratch.path()).await.map_err(DeploymentError::from)).await?;
            let current = checkout.pull(reviewed, branch, number, lifetime, Timestamp::now()).await?;
            let same = matches!(current, Pull::Stage(current) if current == preview) && checkout.head(reviewed, branch).await? == production;
            same.ok_or(DeliveryError::RevisionAdvanced)?;
            let basis = observed.generations.get(&preview.pull).copied();
            let host = Host { root: source.path().to_owned(), ..trusted.host };
            let applied = Box::pin(apply_preview(reviewed, (trusted.definition.into_document(), trusted.document), (environment, &observed.storage), &host, template, preview, basis)).await?;
            report(Ok(applied), emit)
        }
        Pull::Retire(promotion) => {
            let prepared = async {
                let source = checkout.head(run, branch).await?;
                checkout.prepare(source).await
            }
            .await;
            let (trusted, retired) = match prepared {
                Ok(trusted) => {
                    let retired = async {
                        let state = trusted.state(environment, github.id()).await?;
                        match state.previews.get(&number) {
                            Some(active) => retire(&trusted, (environment, &state.storage), active, emit).await,
                            None => Ok(()),
                        }
                    }
                    .await;
                    (Some(trusted), retired)
                }
                Err(error) => (None, Err(error)),
            };
            let promoted = match promotion {
                Ok(Some(source)) => Box::pin(promote(checkout, branch, environment, source, trusted, emit)).await,
                Ok(None) => Ok(()),
                Err(error) => Err(error.into()),
            };
            DeploymentError::all([promoted, retired].into_iter().filter_map(Result::err))
        }
    }
}

async fn retire(
    trusted: &Prepared,
    (environment, storage): (&Name, &ClaimStore),
    active: &ActivePreview,
    emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    match Box::pin(retire_preview(&trusted.run, (trusted.definition.document(), &trusted.document), (environment, storage), &trusted.host, active)).await? {
        Some(applied) => {
            let partial = applied.partial().then_some(DeploymentError::Unresolved("preview removals"));
            let printed = emit(&Report::Removed(Box::new(applied))).err();
            DeploymentError::all(printed.into_iter().chain(partial))
        }
        None => Ok(()),
    }
}

async fn watch(run: &Run, checkout: &Checkout<'_>, branch: &str, environment: &Name, emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let source = checkout.head(run, branch).await?;
    let trusted = checkout.prepare(source).await?;
    let state = trusted.state(environment, checkout.github.id()).await?;
    let now = Timestamp::now();
    let mut failures = Vec::new();
    for active in state.previews.values() {
        let expiry = async {
            let expired = active.preview.expires <= now || matches!(checkout.pull(&trusted.run, branch, active.preview.pull, None, now).await?, Pull::Retire(_) | Pull::OtherBranch);
            if expired { retire(&trusted, (environment, &state.storage), active, emit).await } else { Ok(()) }
        }
        .await;
        failures.extend(expiry.err());
    }
    let drift = async {
        let applied = checkout.reuse_or_prepare(state.applied.ok_or(DeliveryError::UnrecordedRelease)?, Some(trusted)).await?;
        let actual = &applied.definition.document().backend;
        (*actual == state.backend).ok_or_else(|| DeliveryError::CheckoutBackend { expected: state.backend.clone(), actual: actual.clone() })?;
        let plan =
            crate::plan::inspect(&applied.run, applied.definition.document(), &Target::Named(environment.clone()), &applied.host).await.map_err(|error| applied.definition.with_source(error))?;
        let report = Report::Plan(Box::new(plan));
        let printed = emit(&report).err();
        DeploymentError::all(printed.into_iter().chain(report.into_failure()))
    }
    .await;
    DeploymentError::all(drift.err().into_iter().chain(failures))
}

fn report(result: Result<crate::rollout::Applied, DeploymentError>, emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let report = Report::Applied(ApplyReport::of(result)?);
    let printed = emit(&report).err();
    DeploymentError::all(printed.into_iter().chain(report.into_failure()))
}

// --- [CHECKOUTS]

impl Checkout<'_> {
    async fn head(&self, run: &Run, branch: &str) -> Result<ReleaseSource, DeploymentError> { run.bounded(async || self.github.head(branch).await.map_err(DeploymentError::from)).await }

    async fn pull(&self, run: &Run, branch: &str, number: NonZero<u64>, lifetime: Option<Duration>, at: Timestamp) -> Result<Pull, DeploymentError> {
        run.bounded(async || self.github.pull(branch, number, lifetime, at).await.map_err(DeploymentError::from)).await
    }

    async fn prepare(&self, revision: ReleaseSource) -> Result<Prepared, DeploymentError> {
        let (checkout, host, packages) = self
            .run
            .bounded(async || {
                let checkout = self.github.checkout(revision, self.credential, self.scratch.path()).await?;
                let packages = install(checkout.path(), self.host).await?;
                let host = Host { root: checkout.path().to_owned(), path: OsString::clone(&packages.path), ..self.host.clone() };
                Ok::<_, DeploymentError>((checkout, host, packages))
            })
            .await?;
        let definition = Definition::load(self.run, &host).await?;
        let document = definition.value()?;
        Ok(Prepared { run: self.run.within(definition.document().timeout), source: revision, host, definition, document, _checkout: checkout, _packages: packages })
    }

    async fn reuse_or_prepare(&self, revision: ReleaseSource, held: Option<Prepared>) -> Result<Prepared, DeploymentError> {
        match held {
            Some(prepared) if prepared.source == revision => Ok(prepared),
            other => {
                drop(other);
                self.prepare(revision).await
            }
        }
    }
}

impl Prepared {
    async fn state(&self, environment: &Name, repository: NonZero<u64>) -> Result<State, DeploymentError> {
        let read = self.run.bounded(async || Box::pin(preview::state(self.definition.document(), environment, &self.host, repository)).await.map_err(DeploymentError::from));
        read.await.map_err(|error| self.definition.with_source(error))
    }
}
