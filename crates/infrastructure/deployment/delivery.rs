use core::fmt;
use core::num::NonZero;
use std::env;
use std::ffi::OsString;

use jiff::Timestamp;
use octocrab::Octocrab;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;
use zirbana::app::process::CronExpression;
use zirbana::names::Name;
use zirbana::quantities::Duration;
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

#[derive(Debug, Default, Deserialize)]
#[cfg_attr(feature = "clap", derive(clap::Args))]
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    #[cfg_attr(feature = "clap", arg(long, global = true, env = "ZIRBANA_DELIVERY_ENVIRONMENT"))]
    pub environment: Option<Name>,
    #[cfg_attr(feature = "clap", arg(long, global = true, env = "GITHUB_REPOSITORY", help = "Repository as owner/name, inferred from this checkout when omitted"))]
    pub repository: Option<String>,
    #[cfg_attr(feature = "clap", arg(long, global = true, env = "ZIRBANA_DELIVERY_BRANCH", help = "Production branch, using the repository default when omitted"))]
    pub branch: Option<String>,
    #[cfg_attr(feature = "clap", arg(long, global = true, env = "ZIRBANA_DELIVERY_PREVIEW", help = "Named environment used as an isolated preview template"))]
    pub preview: Option<Name>,
    #[cfg_attr(feature = "clap", arg(long, global = true, env = "ZIRBANA_DELIVERY_PREVIEW_FOR", help = "Maximum preview lifetime from pull request creation"))]
    pub preview_for: Option<Duration>,
}

#[derive(Debug)]
#[cfg_attr(feature = "clap", derive(clap::Subcommand))]
pub enum Action {
    #[cfg_attr(feature = "clap", command(about = "Promote the current production branch revision"))]
    Promote,
    #[cfg_attr(feature = "clap", command(about = "Reconcile one pull request and its preview"))]
    Preview { number: NonZero<u64> },
    #[cfg_attr(feature = "clap", command(about = "Observe the applied release and retire expired previews"))]
    Drift,
    #[cfg_attr(feature = "clap", command(about = "Print the GitHub Actions workflow"))]
    Pipeline {
        #[cfg_attr(feature = "clap", arg(long))]
        runner: Option<String>,
        #[cfg_attr(feature = "clap", arg(long, help = "Five-field cron schedule for drift and preview expiry"))]
        schedule: Option<CronExpression>,
        #[cfg_attr(feature = "clap", arg(long, help = "Generate from explicit options without evaluating a definition"))]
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
    github: &'delivery GitHub<'delivery>,
    host: &'delivery Host,
    credential: Option<&'delivery SecretString>,
    scratch: TempDir,
    within: Option<Duration>,
}

struct Prepared {
    host: Host,
    definition: Definition,
    document: Value,
    _checkout: TempDir,
    _packages: Installed,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub async fn deliver(
    run: &mut Run,
    host: &Host,
    within: Option<Duration>,
    mut settings: Settings,
    mut action: Option<Action>,
    mut emit: impl FnMut(&Report) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let loaded = match action {
        Some(Action::Pipeline { no_definition: true, .. }) => {
            run.bound(within);
            None
        }
        _ => match Definition::load(run, host, within).await {
            Err(DeploymentError::Definition(error)) if matches!(*error, DefinitionError::Missing) && settings.environment.is_some() => None,
            loaded => Some(loaded?),
        },
    };
    if let Some(zirbana::provider::github::Delivery::GitHub(config)) = loaded.and_then(|definition| definition.into_document().delivery) {
        settings.environment = settings.environment.or_else(|| Some(config.production.name().clone()));
        settings.repository = settings.repository.or_else(|| config.repository.map(|repository| repository.to_string()));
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
    let builder = stated("GITHUB_API_URL").map_or_else(|| Ok(Octocrab::builder()), |uri| Octocrab::builder().base_uri(uri)).map_err(GitHubError::from)?;
    let client = token.iter().fold(builder, |builder, token| builder.personal_token(token.clone())).build().map_err(GitHubError::from)?;
    let repository = settings.repository.clone().map_or_else(|| github_origin(&host.root), Ok)?;
    let (owner, name) =
        repository.strip_suffix(".git").unwrap_or(&repository).split_once('/').filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/')).ok_or(DeliveryError::Repository)?;
    let github = run.bounded(async || GitHub::open(&client, owner, name).await.map_err(DeploymentError::from)).await?;
    let branch = github.branch(settings.branch.as_deref())?;
    if let Some(Action::Pipeline { runner, schedule, .. }) = &action {
        return emit(&pipeline(runner.as_deref(), schedule.as_ref(), branch)?);
    }
    let trigger = run.bounded(async || triggers::select(action, branch).await).await?;
    let checkout = Checkout { github: &github, host, credential: token.as_ref(), scratch: TempDir::new()?, within };
    match trigger {
        Trigger::Branch => {
            let source = checkout.head(run, branch).await?;
            promote(run, &checkout, branch, environment, source, &mut emit).await
        }
        Trigger::ChangeRequest(number) => reconcile_preview(run, &checkout, branch, environment, number, preview, &mut emit).await,
        Trigger::Drift => watch(run, &checkout, branch, environment, &mut emit).await,
        Trigger::Ignored => Ok(()),
    }
}

// --- [RELEASES]

async fn promote(
    run: &mut Run,
    checkout: &Checkout<'_>,
    branch: &str,
    environment: &Name,
    source: ReleaseSource,
    emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>,
) -> Result<(), DeploymentError> {
    let prepared = checkout.prepare(run, source).await?;
    let state = prepared.state(run, environment, checkout.github.id()).await?;
    (checkout.head(run, branch).await? == source).ok_or(DeliveryError::RevisionAdvanced)?;
    let applied = async {
        let proposal = Proposal::prepare(run, prepared.definition.document(), environment, &prepared.host, None).await?;
        report(proposal.apply(run, Some(Promotion { source, expected: Some(state.basis) })).await, emit)
    };
    applied.await.map_err(|error| prepared.definition.with_source(error))
}

async fn reconcile_preview(
    run: &mut Run,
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
            let trusted = checkout.prepare(run, production).await?;
            let observed = trusted.state(run, environment, github.id()).await?;
            let source = run.bounded(async || github.checkout(preview.source, checkout.credential, checkout.scratch.path()).await.map_err(DeploymentError::from)).await?;
            let current = checkout.pull(run, branch, number, lifetime, Timestamp::now()).await?;
            let same = matches!(current, Pull::Stage(current) if current == preview) && checkout.head(run, branch).await? == production;
            same.ok_or(DeliveryError::RevisionAdvanced)?;
            let basis = observed.generations.get(&preview.pull).copied();
            let host = Host { root: source.path().to_owned(), ..trusted.host };
            let applied = Box::pin(apply_preview(run, (trusted.definition.into_document(), trusted.document), environment, &host, template, preview, basis)).await?;
            report(Ok(applied), emit)
        }
        Pull::Retire(promotion) => {
            let retired = async {
                let source = checkout.head(run, branch).await?;
                let trusted = checkout.prepare(run, source).await?;
                let state = trusted.state(run, environment, github.id()).await?;
                match state.previews.get(&number) {
                    Some(active) => retire(run, &trusted, environment, active, emit).await,
                    None => Ok(()),
                }
            }
            .await;
            let promoted = match promotion {
                Ok(Some(source)) => promote(run, checkout, branch, environment, source, emit).await,
                Ok(None) => Ok(()),
                Err(error) => Err(error.into()),
            };
            DeploymentError::all([promoted, retired].into_iter().filter_map(Result::err))
        }
    }
}

async fn retire(run: &mut Run, trusted: &Prepared, environment: &Name, active: &ActivePreview, emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    match Box::pin(retire_preview(run, trusted.definition.document(), &trusted.document, environment, &trusted.host, active)).await? {
        Some(applied) => {
            let partial = applied.partial().then_some(DeploymentError::Unresolved("preview removals"));
            let printed = emit(&Report::Removed(Box::new(applied))).err();
            DeploymentError::all(printed.into_iter().chain(partial))
        }
        None => Ok(()),
    }
}

async fn watch(run: &mut Run, checkout: &Checkout<'_>, branch: &str, environment: &Name, emit: &mut impl FnMut(&Report) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let source = checkout.head(run, branch).await?;
    let trusted = checkout.prepare(run, source).await?;
    let state = trusted.state(run, environment, checkout.github.id()).await?;
    let now = Timestamp::now();
    let mut failures = Vec::new();
    for active in state.previews.values() {
        let expiry = async {
            let expired = active.preview.expires <= now || matches!(checkout.pull(run, branch, active.preview.pull, None, now).await?, Pull::Retire(_) | Pull::OtherBranch);
            if expired { retire(run, &trusted, environment, active, emit).await } else { Ok(()) }
        }
        .await;
        failures.extend(expiry.err());
    }
    let drift = async {
        let applied = checkout.prepare(run, state.applied.ok_or(DeliveryError::UnrecordedRelease)?).await?;
        let actual = &applied.definition.document().backend;
        (*actual == state.backend).ok_or_else(|| DeliveryError::CheckoutBackend { expected: state.backend.clone(), actual: actual.clone() })?;
        let plan = crate::plan::inspect(run, applied.definition.document(), &Target::Named(environment.clone()), &applied.host).await.map_err(|error| applied.definition.with_source(error))?;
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
    async fn head(&self, run: &mut Run, branch: &str) -> Result<ReleaseSource, DeploymentError> { run.bounded(async || self.github.head(branch).await.map_err(DeploymentError::from)).await }

    async fn pull(&self, run: &mut Run, branch: &str, number: NonZero<u64>, lifetime: Option<Duration>, at: Timestamp) -> Result<Pull, DeploymentError> {
        run.bounded(async || self.github.pull(branch, number, lifetime, at).await.map_err(DeploymentError::from)).await
    }

    async fn prepare(&self, run: &mut Run, revision: ReleaseSource) -> Result<Prepared, DeploymentError> {
        let (checkout, host, packages) = run
            .bounded(async || {
                let checkout = self.github.checkout(revision, self.credential, self.scratch.path()).await?;
                let packages = install(checkout.path(), self.host).await?;
                let host = Host { root: checkout.path().to_owned(), path: OsString::clone(&packages.path), ..self.host.clone() };
                Ok::<_, DeploymentError>((checkout, host, packages))
            })
            .await?;
        let definition = Definition::load(run, &host, self.within).await?;
        let document = definition.value()?;
        Ok(Prepared { host, definition, document, _checkout: checkout, _packages: packages })
    }
}

impl Prepared {
    async fn state(&self, run: &mut Run, environment: &Name, repository: NonZero<u64>) -> Result<State, DeploymentError> {
        let read = run.bounded(async || Box::pin(preview::state(self.definition.document(), environment, &self.host, repository)).await.map_err(DeploymentError::from));
        read.await.map_err(|error| self.definition.with_source(error))
    }
}
