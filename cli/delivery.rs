use core::num::NonZero;
use std::env;
use std::path::Path;
use std::process::Stdio;

use itertools::Itertools;
use jiff::Timestamp;
use octocrab::Octocrab;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_deployment::delivery::workflow::Workflow;
use zirbana_deployment::delivery::{self, ActivePreview, GitHub, Pull, apply_preview, github_origin, retire_preview};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::plan::Target;
use zirbana_deployment::report::Plan;
use zirbana_deployment::rollout::{Applied, Promotion};
use zirbana_document::delivery::Cron5;
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_document::wire::read;
use zirbana_state::journal::ReleaseSource;
use zirbana_terminal::process::Group;

use crate::definition::{Declaration, Language};
use crate::deployment::{ApplicationReport, report_apply};
use crate::error::{CliError, DefinitionError, DeliveryFailure, Found, Operation};
use crate::project::{Project, blocked, load};
use crate::report::{json, show};

const TOKEN: &str = "GITHUB_TOKEN";

#[derive(Debug, clap::Args)]
#[command(about = "Deliver an exact GitHub revision and reconcile preview lifetimes")]
pub(crate) struct Delivery {
    #[command(subcommand)]
    action: Option<Action>,
    #[command(flatten)]
    settings: Settings,
    #[arg(long, global = true, help = "Print each result as compact JSON")]
    json: bool,
}

#[derive(Debug, Default, clap::Args, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Settings {
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_ENVIRONMENT")]
    environment: Option<Name>,
    #[arg(long, global = true, env = "GITHUB_REPOSITORY", help = "Repository as owner/name, inferred from this checkout when omitted")]
    repository: Option<String>,
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_BRANCH", help = "Production branch, using the repository default when omitted")]
    branch: Option<String>,
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_PREVIEW", help = "Named environment used as an isolated preview template")]
    preview: Option<Name>,
    #[arg(long, global = true, env = "ZIRBANA_DELIVERY_PREVIEW_FOR", help = "Maximum preview lifetime from pull request creation")]
    preview_for: Option<Duration>,
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum Action {
    #[command(about = "Promote the current production branch revision")]
    Promote,
    #[command(about = "Reconcile one pull request and its preview")]
    Pull { number: NonZero<u64> },
    #[command(about = "Observe the applied release and retire expired previews")]
    Drift,
    #[command(about = "Print the GitHub Actions workflow")]
    Workflow {
        #[arg(long)]
        runner: Option<String>,
        #[arg(long, help = "Five-field cron schedule for drift and preview expiry")]
        schedule: Option<Cron5>,
        #[arg(long, help = "Generate from explicit options without evaluating a declaration")]
        no_declaration: bool,
    },
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Evidence<'delivery> {
    Workflow(Value),
    Plan(&'delivery Plan),
    Application(ApplicationReport<'delivery>),
    Retired(&'delivery zirbana_deployment::retirement::Applied),
}

impl Evidence<'_> {
    fn print(&self, structured: bool) -> Result<(), CliError> {
        match self {
            Self::Workflow(workflow) => json(workflow, !structured),
            Self::Plan(plan) => show(*plan, structured),
            Self::Application(report) => show(report, structured),
            Self::Retired(retired) => show(*retired, structured),
        }
    }
}

#[derive(Deserialize)]
struct PullEvent {
    number: NonZero<u64>,
}

enum Trigger {
    Head,
    Ignore,
    Pull(NonZero<u64>),
    Drift,
}

struct Prepared {
    _checkout: TempDir,
    host: Host,
    written: Declaration,
    declaration: Value,
    _python: Option<TempDir>,
}

impl Delivery {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        let Self { action, settings, json } = self;
        blocked(async {
            let host = project.controller(project.directory()?)?;
            let mut run = Run::new("deliver", host.started).with_signals()?;
            Box::pin(reconcile(&mut run, &host, project.within(), settings, action, |evidence| evidence.print(json))).await
        })
    }
}

pub(crate) async fn reconcile(
    run: &mut Run,
    host: &Host,
    within: Option<Duration>,
    mut settings: Settings,
    mut action: Option<Action>,
    mut emit: impl FnMut(Evidence<'_>) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let no_declaration = matches!(action, Some(Action::Workflow { no_declaration: true, .. }));
    let loaded = if no_declaration {
        run.bound(within);
        None
    } else { Some(load(run, host, within).await) };
    match loaded {
        Some(Ok(written)) => match written.project.into_document().delivery {
            Some(zirbana_document::delivery::Delivery::GitHub(config)) => {
                settings.environment = settings.environment.or_else(|| Some(config.production.name().clone()));
                settings.repository = settings.repository.or_else(|| config.repository.map(|repository| repository.to_string()));
                settings.branch = settings.branch.or(config.branch);
                let (preview, lifetime) = config.preview.map_or((None, None), |preview| (Some(preview.environment.name().clone()), Some(preview.lifetime)));
                settings.preview = settings.preview.or(preview);
                settings.preview_for = settings.preview_for.or(lifetime);
                if let Some(Action::Workflow { runner, schedule, .. }) = &mut action {
                    *runner = runner.take().or(config.runner);
                    *schedule = schedule.take().or(config.drift);
                }
            }
            None => (),
        },
        Some(Err(CliError::Definition(DefinitionError::Definitions { found: Found::Neither }))) if settings.environment.is_some() => (),
        Some(Err(error)) => return Err(error),
        None => (),
    }
    let environment = settings.environment.as_ref().ok_or(DeliveryFailure::DeliveryEnvironment)?;
    let preview = match (&settings.preview, settings.preview_for) {
        (Some(template), Some(lifetime)) => Some((template, lifetime)),
        (None, None) => None,
        _ => return Err(DeliveryFailure::PreviewSettings.into()),
    };
    match (&action, &settings.branch) {
        (Some(Action::Workflow { runner, schedule, .. }), Some(branch)) => workflow(runner.as_deref(), schedule.as_ref(), environment, branch, preview, emit),
        _ => {
            let token = env::var(TOKEN).ok().filter(|token| !token.is_empty()).map(SecretString::from);
            let builder = match env::var("GITHUB_API_URL").ok().filter(|url| !url.is_empty()) {
                Some(uri) => Octocrab::builder().base_uri(uri)?,
                None => Octocrab::builder(),
            };
            let client = match &token {
                Some(token) => builder.personal_token(token.clone()),
                None => builder,
            }
            .build()?;
            let repository = settings.repository.map_or_else(|| github_origin(&host.root).map_err(CliError::from), Ok)?;
            let (owner, name) = repository
                .strip_suffix(".git")
                .unwrap_or(&repository)
                .split_once('/')
                .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
                .ok_or(DeliveryFailure::DeliveryRepository)?;
            let github = run.bounded(async || GitHub::open(&client, owner, name).await.map_err(CliError::from)).await?;
            let branch = github.branch(settings.branch.as_deref())?;
            match action {
                Some(Action::Workflow { runner, schedule, .. }) => workflow(runner.as_deref(), schedule.as_ref(), environment, branch, preview, emit),
                action => {
                    let selection = run.bounded(async || trigger(action, branch).await).await?;
                    match selection {
                        Trigger::Ignore => Ok(()),
                        selection => {
                            let checkout = Checkout { github: &github, host, credential: token.as_ref(), scratch: TempDir::new().map_err(|source| Operation::Scratch.failure(source))?, within };
                            match selection {
                                Trigger::Head => {
                                    let source = checkout.head(run, branch).await?;
                                    promote(run, &checkout, branch, environment, source, &mut emit).await
                                }
                                Trigger::Pull(number) => pull(run, &checkout, branch, environment, number, preview, &mut emit).await,
                                Trigger::Drift => observe(run, &checkout, branch, environment, &mut emit).await,
                                Trigger::Ignore => Ok(()),
                            }
                        }
                    }
                }
            }
        }
    }
}

fn workflow(
    runner: Option<&str>,
    schedule: Option<&Cron5>,
    environment: &Name,
    branch: &str,
    preview: Option<(&Name, Duration)>,
    mut emit: impl FnMut(Evidence<'_>) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let runner = runner.ok_or(DeliveryFailure::WorkflowRunner)?;
    let schedule = schedule.map(AsRef::as_ref);
    emit(Evidence::Workflow(Workflow { runner, environment, branch, preview, schedule }.document()))
}

async fn trigger(action: Option<Action>, branch: &str) -> Result<Trigger, CliError> {
    match (action, env::var("GITHUB_EVENT_NAME").ok().as_deref()) {
        (Some(Action::Promote), _) | (None, None | Some("workflow_dispatch")) => Ok(Trigger::Head),
        (Some(Action::Drift), _) | (None, Some("schedule")) => Ok(Trigger::Drift),
        (Some(Action::Pull { number }), _) => Ok(Trigger::Pull(number)),
        (None, Some(event @ ("pull_request" | "pull_request_target"))) => {
            let path = env::var_os("GITHUB_EVENT_PATH").ok_or_else(|| DeliveryFailure::DeliveryEvent(event.to_owned()))?;
            let payload = fs_err::tokio::read(path).await.map_err(|source| Operation::Event.failure(source))?;
            let PullEvent { number } = read(&payload).map_err(DeliveryFailure::EventPayload)?;
            Ok(Trigger::Pull(number))
        }
        (None, Some("push")) => {
            let reference = env::var("GITHUB_REF").map_err(|_| DeliveryFailure::DeliveryEvent("push".to_owned()))?;
            let production = octocrab::params::repos::Reference::Branch(branch.to_owned());
            Ok(if reference == production.full_ref_url() { Trigger::Head } else { Trigger::Ignore })
        }
        (None, Some(event)) => Err(DeliveryFailure::DeliveryEvent(event.to_owned()).into()),
        (Some(Action::Workflow { .. }), _) => Ok(Trigger::Ignore),
    }
}

async fn promote(run: &mut Run, checkout: &Checkout<'_>, branch: &str, environment: &Name, source: ReleaseSource, emit: &mut impl FnMut(Evidence<'_>) -> Result<(), CliError>) -> Result<(), CliError> {
    let github = checkout.github;
    let prepared = checkout.prepare(run, source).await?;
    let state = prepared.state(run, environment, github.id()).await?;
    (checkout.head(run, branch).await? == source).then_some(()).ok_or(DeliveryFailure::RevisionAdvanced)?;
    let proposal = zirbana_deployment::plan::Proposal::prepare(run, prepared.written.document(), environment, &prepared.host, None).await.map_err(|error| prepared.written.attach(error.into()))?;
    applied_report(proposal.apply(run, Some(Promotion { source, expected: Some(state.basis) })).await, emit).map_err(|error| prepared.written.attach(error))
}

async fn pull(
    run: &mut Run,
    checkout: &Checkout<'_>,
    branch: &str,
    environment: &Name,
    number: NonZero<u64>,
    configured: Option<(&Name, Duration)>,
    emit: &mut impl FnMut(Evidence<'_>) -> Result<(), CliError>,
) -> Result<(), CliError> {
    let github = checkout.github;
    let lifetime = configured.map(|(_, lifetime)| lifetime);
    match checkout.pull(run, branch, number, lifetime, Timestamp::now()).await? {
        Pull::OtherBranch | Pull::OpenWithoutPreview => Ok(()),
        Pull::Stage(preview) => {
            let Some((template, _)) = configured else { return Ok(()) };
            let production = checkout.head(run, branch).await?;
            let trusted = checkout.prepare(run, production).await?;
            let observed = trusted.state(run, environment, github.id()).await?;
            let source = run.bounded(async || Ok::<_, CliError>(github.checkout(preview.source, checkout.credential, checkout.scratch.path()).await?)).await?;
            let current = checkout.pull(run, branch, number, lifetime, Timestamp::now()).await?;
            let same = matches!(current, Pull::Stage(current) if current == preview) && checkout.head(run, branch).await? == production;
            same.then_some(()).ok_or(DeliveryFailure::RevisionAdvanced)?;
            let basis = observed.generations.get(&preview.pull).copied();
            let mut host = trusted.host;
            host.root = source.path().to_owned();
            let applied = Box::pin(apply_preview(run, (trusted.written.project.into_document(), trusted.declaration), environment, &host, template, preview, basis)).await?;
            applied_report(Ok(applied), emit)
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
            CliError::multiple([promoted, retired].into_iter().filter_map(Result::err))
        }
    }
}

async fn observe(run: &mut Run, checkout: &Checkout<'_>, branch: &str, environment: &Name, emit: &mut impl FnMut(Evidence<'_>) -> Result<(), CliError>) -> Result<(), CliError> {
    let github = checkout.github;
    let source = checkout.head(run, branch).await?;
    let trusted = checkout.prepare(run, source).await?;
    let state = trusted.state(run, environment, github.id()).await?;
    let now = Timestamp::now();
    let mut failures = Vec::new();
    for active in state.previews.values() {
        let expiry = async {
            let expired = if active.preview.expires <= now { true } else { matches!(checkout.pull(run, branch, active.preview.pull, None, now).await?, Pull::Retire(_) | Pull::OtherBranch) };
            if expired { retire(run, &trusted, environment, active, emit).await } else { Ok(()) }
        }
        .await;
        failures.extend(expiry.err());
    }
    let drift = async {
        let applied = checkout.prepare(run, state.applied.ok_or(DeliveryFailure::UnrecordedRelease)?).await?;
        (applied.written.document().backend == state.backend)
            .then_some(())
            .ok_or_else(|| DeliveryFailure::CheckoutBackend { expected: state.backend, actual: applied.written.document().backend.clone() })?;
        let plan =
            zirbana_deployment::plan::inspect(run, applied.written.document(), &Target::Named(environment.clone()), &applied.host).await.map_err(|error| applied.written.attach(error.into()))?;
        let printed = emit(Evidence::Plan(&plan));
        CliError::multiple(printed.err().into_iter().chain(plan.partial().then(|| DeploymentError::PartialPlan(Box::new(plan)).into())))
    }
    .await;
    CliError::multiple(drift.err().into_iter().chain(failures))
}

struct Checkout<'delivery> {
    github: &'delivery GitHub<'delivery>,
    host: &'delivery Host,
    credential: Option<&'delivery SecretString>,
    scratch: TempDir,
    within: Option<Duration>,
}

impl Checkout<'_> {
    async fn head(&self, run: &mut Run, branch: &str) -> Result<ReleaseSource, CliError> { run.bounded(async || self.github.head(branch).await.map_err(CliError::from)).await }

    async fn pull(&self, run: &mut Run, branch: &str, number: NonZero<u64>, lifetime: Option<Duration>, at: Timestamp) -> Result<Pull, CliError> {
        run.bounded(async || self.github.pull(branch, number, lifetime, at).await.map_err(CliError::from)).await
    }

    async fn prepare(&self, run: &mut Run, revision: ReleaseSource) -> Result<Prepared, CliError> {
        let (checkout, host, python) = run
            .bounded(async || {
                let checkout = self.github.checkout(revision, self.credential, self.scratch.path()).await?;
                let root = checkout.path();
                let mut host = Host { root: root.to_owned(), ..self.host.clone() };
                let python = match Language::detect(root).await? {
                    Language::TypeScript => {
                        let installers: [(&str, &str, &[&str]); 4] = [
                            ("pnpm-lock.yaml", "pnpm", &["install", "--frozen-lockfile"]),
                            ("package-lock.json", "npm", &["ci"]),
                            ("bun.lock", "bun", &["install", "--frozen-lockfile"]),
                            ("yarn.lock", "yarn", &["install", "--immutable"]),
                        ];
                        let (present, failures): (Vec<_>, Vec<_>) = futures::future::join_all(installers.into_iter().map(async |(file, program, arguments)| {
                            let present = fs_err::tokio::try_exists(root.join(file)).await.map_err(|source| Operation::DeclarationDependencies.failure(source))?;
                            Ok::<_, CliError>(present.then_some((file, program, arguments)))
                        }))
                        .await.into_iter().partition_result();
                        CliError::multiple(failures)?;
                        let candidates = present.into_iter().flatten().collect::<Vec<_>>();
                        match candidates.as_slice() {
                            [] => (),
                            [(_, program, arguments)] => dependencies(root, &host, program, arguments, None).await?,
                            many => return Err(DeliveryFailure::PackageManagers(many.iter().map(|(file, _, _)| *file).collect()).into()),
                        }
                        None
                    }
                    Language::Python => {
                        let (locked, project) = tokio::join!(fs_err::tokio::try_exists(root.join("uv.lock")), fs_err::tokio::try_exists(root.join("pyproject.toml")));
                        let reading = |source| Operation::DeclarationDependencies.failure(source);
                        match (locked.map_err(reading)?, project.map_err(reading)?) {
                            (false, false) => None,
                            (locked, _) => {
                                let environment = tempfile::tempdir().map_err(|source| Operation::Scratch.failure(source))?;
                                let arguments: &[&str] = if locked { &["sync", "--locked"] } else { &["sync"] };
                                dependencies(root, &host, "uv", arguments, Some(environment.path())).await?;
                                host.path = env::join_paths(core::iter::once(environment.path().join("bin")).chain(env::split_paths(&host.path))).map_err(DeliveryFailure::from)?;
                                Some(environment)
                            }
                        }
                    }
                };
                Ok::<_, CliError>((checkout, host, python))
            })
            .await?;
        let written = load(run, &host, self.within).await?;
        let declaration = written.value()?;
        Ok(Prepared { _checkout: checkout, host, written, declaration, _python: python })
    }
}

impl Prepared {
    async fn state(&self, run: &mut Run, environment: &Name, repository: NonZero<u64>) -> Result<delivery::State, CliError> {
        run.bounded(async || Box::pin(delivery::state(self.written.document(), environment, &self.host, repository)).await.map_err(CliError::from)).await.map_err(|error| self.written.attach(error))
    }
}

async fn dependencies(root: &Path, host: &Host, program: &'static str, args: &[&str], python: Option<&Path>) -> Result<(), CliError> {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .args(args)
        .env("PATH", &host.path)
        .env_remove(TOKEN)
        .env_remove(zirbana_document::provider::doppler::TOKEN)
        .env_remove(zirbana_document::registry::DOCKER_AUTH_CONFIG)
        .stdin(Stdio::null())
        .stdout(std::io::stderr());
    python.into_iter().for_each(|directory| {
        command.env("UV_PROJECT_ENVIRONMENT", directory);
    });
    let mut child = Group::spawn(&mut command).map_err(|source| Operation::DeclarationDependencies.failure(source))?;
    let status = child.wait().await.map_err(|source| Operation::DeclarationDependencies.failure(source))?;
    status.success().then_some(()).ok_or_else(|| DeliveryFailure::DeclarationDependencies { program, status }.into())
}

async fn retire(run: &mut Run, trusted: &Prepared, environment: &Name, active: &ActivePreview, emit: &mut impl FnMut(Evidence<'_>) -> Result<(), CliError>) -> Result<(), CliError> {
    let applied = Box::pin(retire_preview(run, trusted.written.document(), &trusted.declaration, environment, &trusted.host, active)).await?;
    applied.map_or(Ok(()), |applied| {
        let printed = emit(Evidence::Retired(&applied));
        CliError::multiple(printed.err().into_iter().chain(applied.partial().then_some(CliError::Partial("preview retirement operations"))))
    })
}

fn applied_report(result: Result<Applied, DeploymentError>, emit: &mut impl FnMut(Evidence<'_>) -> Result<(), CliError>) -> Result<(), CliError> {
    let ((), failure) = report_apply(result, |report| emit(Evidence::Application(report)))?;
    failure.map_or(Ok(()), Err)
}
