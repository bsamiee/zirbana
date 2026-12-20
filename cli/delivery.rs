use core::num::NonZero;
use std::env;
use std::path::Path;
use std::process::{ExitStatus, Stdio};

use jiff::Timestamp;
use octocrab::Octocrab;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_deployment::delivery::workflow::Workflow;
use zirbana_deployment::delivery::{ActivePreview, DeliveryError, GitHub, PreviewError, Pull, apply_preview, delivery_state, retire_preview};
use zirbana_deployment::rollout::Promotion;
use zirbana_deployment::host::Run;
use zirbana_deployment::plan::Target;
use zirbana_document::definition::Document;
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_state::journal::ReleaseSource;

use crate::error::CliError;
use crate::definition::Language;
use crate::project::{Project, blocked, load};

const TOKEN: &str = "GITHUB_TOKEN";

#[derive(Debug, clap::Args)]
#[command(about = "Deliver an exact GitHub revision and reconcile preview lifetimes")]
pub(crate) struct Delivery {
    #[arg(env = "ZIRBANA_DELIVERY_ENVIRONMENT")]
    environment: Option<Name>,
    #[arg(long, env = "GITHUB_REPOSITORY", help = "Repository as owner/name, inferred from this checkout when omitted")]
    repository: Option<String>,
    #[arg(long, env = "ZIRBANA_DELIVERY_BRANCH", help = "Production branch, using the repository default when omitted")]
    branch: Option<String>,
    #[arg(long, conflicts_with = "drift", help = "Reconcile this pull request")]
    pull: Option<NonZero<u64>>,
    #[arg(long, env = "ZIRBANA_DELIVERY_PREVIEW", help = "Named environment used as an isolated preview template")]
    preview: Option<Name>,
    #[arg(long, env = "ZIRBANA_DELIVERY_PREVIEW_FOR", help = "Maximum preview lifetime from pull request creation")]
    preview_for: Option<Duration>,
    #[arg(long, help = "Observe the applied revision and retire expired previews")]
    drift: bool,
    #[arg(long, num_args = 0..=1, value_name = "RUNNER", conflicts_with_all = ["pull", "drift"], help = "Print a GitHub Actions workflow for the declared runner or the given label")]
    workflow: Option<Option<String>>,
    #[arg(long, requires = "workflow", help = "Cron schedule for drift and preview expiry")]
    schedule: Option<String>,
    #[arg(long, env = TOKEN, hide = true)]
    github_token: Option<SecretString>,
    #[command(flatten)]
    host: Project,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error(transparent)]
    GitHub(#[from] DeliveryError),
    #[error(transparent)]
    Preview(#[from] PreviewError),
    #[error("could not identify a GitHub repository; supply --repository owner/name")]
    Repository,
    #[error("select an environment or declare GitHub delivery")]
    Environment,
    #[error("declare a GitHub Actions runner or pass its label to --workflow")]
    Runner,
    #[error("GitHub event {0} does not select a delivery operation")]
    Event(String),
    #[error(transparent)]
    Protocol(#[from] serde_json::Error),
    #[error("the selected GitHub revision changed while delivery prepared it")]
    Advanced,
    #[error("the applied release has no GitHub source receipt")]
    Unrecorded,
    #[error("the checkout read backend {actual}, expected {expected}")]
    Backend { expected: Name, actual: Name },
    #[error("some preview resources could not be retired")]
    PartialRetirement,
    #[error("{program} could not prepare the declaration dependencies: {status}")]
    Dependencies { program: &'static str, status: ExitStatus },
    #[error("the declaration environment could not be added to PATH")]
    Path(#[from] env::JoinPathsError),
    #[error("a preview template and lifetime must be provided together")]
    PreviewSettings,
}

impl From<octocrab::Error> for Error {
    fn from(error: octocrab::Error) -> Self { Self::GitHub(error.into()) }
}

impl From<&Error> for sysexits::ExitCode {
    fn from(error: &Error) -> Self {
        match error {
            Error::Repository | Error::Environment | Error::Runner | Error::PreviewSettings => Self::Usage,
            Error::Unrecorded => Self::NoInput,
            Error::Advanced | Error::Preview(PreviewError::Expired(_) | PreviewError::Changed(_)) => Self::TempFail,
            Error::Protocol(_) | Error::Event(_) => Self::Protocol,
            Error::Backend { .. } => Self::DataErr,
            Error::Preview(PreviewError::Store(error)) => Self::from(error),
            Error::GitHub(_) | Error::Preview(_) | Error::PartialRetirement | Error::Dependencies { .. } => Self::Unavailable,
            Error::Path(_) => Self::Config,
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
    host: zirbana_deployment::host::Host,
    document: Document,
    declaration: Value,
    _python: Option<TempDir>,
}

impl Delivery {
    pub(crate) fn run(mut self) -> Result<(), CliError> {
        blocked(async move {
            let mut run = Run::new("deliver", self.host.started).with_signals()?;
            match (self.environment.is_none(), self.workflow.as_ref()) {
                (false, None | Some(Some(_))) => (),
                _ => {
                    let controller = self.host.controller(env::current_dir()?)?;
                    let (_, document) = load(&mut run, &controller).await?;
                    run.bound(None);
                    if let Some(zirbana_document::delivery::Delivery::GitHub(config)) = document.delivery {
                        self.environment.get_or_insert_with(|| config.production.name().clone());
                        self.repository = self.repository.or_else(|| config.repository.map(|repository| repository.to_string()));
                        self.branch = self.branch.or(config.branch);
                        let (preview, lifetime) = config.preview.map_or((None, None), |preview| (Some(preview.environment.name().clone()), Some(preview.lifetime)));
                        self.preview = self.preview.or(preview);
                        self.preview_for = self.preview_for.or(lifetime);
                        self.schedule = self.schedule.or(config.drift);
                        self.workflow.as_mut().filter(|runner| runner.is_none()).into_iter().for_each(|runner| runner.clone_from(&config.runner));
                    }
                }
            }
            let environment = self.environment.as_ref().ok_or(Error::Environment)?;
            let preview = match (&self.preview, self.preview_for) {
                (Some(template), Some(lifetime)) => Some((template, lifetime)),
                (None, None) => None,
                _ => return Err(Error::PreviewSettings.into()),
            };
            let client = match &self.github_token {
                Some(token) => Octocrab::builder().personal_token(token.clone()),
                None => Octocrab::builder(),
            }
            .build()
            .map_err(Error::from)?;
            let repository = self.repository().await?;
            let (owner, name) = repository.trim_end_matches(".git").split_once('/').filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/')).ok_or(Error::Repository)?;
            let github = GitHub::open(&client, owner, name).await.map_err(Error::from)?;
            let branch = github.branch(self.branch.as_deref()).map_err(Error::from)?;
            match &self.workflow {
                Some(runner) => print(&Workflow { runner: runner.as_deref().ok_or(Error::Runner)?, environment, branch, preview, schedule: self.schedule.as_deref() }.document()),
                None => match self.trigger(branch).await? {
                    Trigger::Ignore => Ok(()),
                    Trigger::Head => self.promote(&mut run, &github, branch, environment, github.head(branch).await.map_err(Error::from)?).await,
                    Trigger::Pull(number) => self.pull(&mut run, &github, branch, environment, number, preview).await,
                    Trigger::Drift => self.observe(&mut run, &github, branch, environment).await,
                },
            }
        })
    }

    async fn repository(&self) -> Result<String, CliError> {
        match &self.repository {
            Some(repository) => Ok(repository.clone()),
            None => {
                let origin = Command::new("git").args(["remote", "get-url", "origin"]).kill_on_drop(true).output().await?;
                let origin = origin.status.success().then(|| String::from_utf8_lossy(&origin.stdout)).ok_or(Error::Repository)?;
                ["https://github.com/", "git@github.com:", "ssh://git@github.com/"]
                    .into_iter()
                    .find_map(|prefix| origin.trim().strip_prefix(prefix))
                    .map(str::to_owned)
                    .ok_or_else(|| Error::Repository.into())
            }
        }
    }

    async fn trigger(&self, branch: &str) -> Result<Trigger, CliError> {
        match (self.drift, self.pull, env::var("GITHUB_EVENT_NAME").ok().as_deref()) {
            (true, _, _) | (_, _, Some("schedule")) => Ok(Trigger::Drift),
            (_, Some(number), _) => Ok(Trigger::Pull(number)),
            (_, _, Some(event @ ("pull_request" | "pull_request_target"))) => {
                let path = env::var_os("GITHUB_EVENT_PATH").ok_or_else(|| Error::Event(event.to_owned()))?;
                let payload = fs_err::tokio::read(path).await?;
                let PullEvent { number } = serde_json::from_slice(&payload).map_err(Error::from)?;
                Ok(Trigger::Pull(number))
            }
            (_, _, Some("push")) => {
                let reference = env::var("GITHUB_REF").map_err(|_| Error::Event("push".to_owned()))?;
                let production = octocrab::params::repos::Reference::Branch(branch.to_owned());
                Ok(match reference == production.full_ref_url() {
                    true => Trigger::Head,
                    false => Trigger::Ignore,
                })
            }
            (_, _, None | Some("workflow_dispatch")) => Ok(Trigger::Head),
            (_, _, Some(event)) => Err(Error::Event(event.to_owned()).into()),
        }
    }

    async fn promote(&self, run: &mut Run, github: &GitHub<'_>, branch: &str, environment: &Name, source: ReleaseSource) -> Result<(), CliError> {
        let prepared = self.prepare(run, github, source).await?;
        let state = delivery_state(&prepared.document, environment, &prepared.host, github.id()).await.map_err(Error::from)?;
        (github.head(branch).await.map_err(Error::from)? == source).then_some(()).ok_or(Error::Advanced)?;
        let proposal = zirbana_deployment::plan::Proposal::prepare(run, &prepared.document, environment, &prepared.host, None).await?;
        let applied = proposal.apply(run, Some(Promotion { source, expected: Some(state.basis) })).await?;
        print(&applied)?;
        Ok(applied.into_result()?)
    }

    async fn pull(&self, run: &mut Run, github: &GitHub<'_>, branch: &str, environment: &Name, number: NonZero<u64>, configured: Option<(&Name, Duration)>) -> Result<(), CliError> {
        let lifetime = configured.map(|(_, lifetime)| lifetime);
        match github.pull(branch, number, lifetime, Timestamp::now()).await.map_err(Error::from)? {
            Pull::OtherBranch | Pull::OpenWithoutPreview => Ok(()),
            Pull::Stage(preview) => {
                let Some((template, _)) = configured else { return Ok(()) };
                let production = github.head(branch).await.map_err(Error::from)?;
                let trusted = self.prepare(run, github, production).await?;
                let observed = delivery_state(&trusted.document, environment, &trusted.host, github.id()).await.map_err(Error::from)?;
                let source = run.bounded(async || Ok::<_, CliError>(github.checkout(preview.source, self.github_token.as_ref(), &env::temp_dir()).await.map_err(Error::from)?)).await?;
                let current = github.pull(branch, number, lifetime, Timestamp::now()).await.map_err(Error::from)?;
                let same = matches!(current, Pull::Stage(current) if current == preview) && github.head(branch).await.map_err(Error::from)? == production;
                same.then_some(()).ok_or(Error::Advanced)?;
                let basis = observed.generations.get(&preview.pull).copied();
                let mut host = trusted.host;
                host.root = source.path().to_owned();
                let applied = apply_preview(run, trusted.document, trusted.declaration, environment, &host, template, preview, basis).await.map_err(Error::from)?;
                print(&applied)?;
                Ok(applied.into_result()?)
            }
            Pull::Retire(promotion) => {
                let retired = async {
                    let trusted = self.prepare(run, github, github.head(branch).await.map_err(Error::from)?).await?;
                    let state = delivery_state(&trusted.document, environment, &trusted.host, github.id()).await.map_err(Error::from)?;
                    match state.previews.get(&number) {
                        Some(active) => retire(run, &trusted, environment, active).await,
                        None => Ok(()),
                    }
                }
                .await;
                let promoted = match promotion {
                    Ok(Some(source)) => self.promote(run, github, branch, environment, source).await,
                    Ok(None) => Ok(()),
                    Err(error) => Err(Error::from(error).into()),
                };
                combined(promoted, retired)
            }
        }
    }

    async fn observe(&self, run: &mut Run, github: &GitHub<'_>, branch: &str, environment: &Name) -> Result<(), CliError> {
        let trusted = self.prepare(run, github, github.head(branch).await.map_err(Error::from)?).await?;
        let state = delivery_state(&trusted.document, environment, &trusted.host, github.id()).await.map_err(Error::from)?;
        let now = Timestamp::now();
        let mut retired = Ok(());
        for active in state.previews.values() {
            let expiry = async {
                let expired = match active.preview.expires <= now {
                    true => true,
                    false => matches!(github.pull(branch, active.preview.pull, None, now).await.map_err(Error::from)?, Pull::Retire(_) | Pull::OtherBranch),
                };
                match expired {
                    true => retire(run, &trusted, environment, active).await,
                    false => Ok(()),
                }
            }
            .await;
            retired = combined(retired, expiry);
        }
        let drift = async {
            let applied = self.prepare(run, github, state.applied.ok_or(Error::Unrecorded)?).await?;
            (applied.document.backend == state.backend).then_some(()).ok_or_else(|| Error::Backend { expected: state.backend, actual: applied.document.backend.clone() })?;
            let plan = zirbana_deployment::plan::inspect(run, &applied.document, &Target::Named(environment.clone()), &applied.host).await?;
            print(&plan)
        }
        .await;
        combined(drift, retired)
    }

    async fn prepare(&self, run: &mut Run, github: &GitHub<'_>, source: ReleaseSource) -> Result<Prepared, CliError> {
        let (checkout, host, python) = run.bounded(async || {
            let checkout = github.checkout(source, self.github_token.as_ref(), &env::temp_dir()).await.map_err(Error::from)?;
            let root = checkout.path();
            let mut host = self.host.controller(root.to_owned())?;
            let python = match (fs_err::tokio::try_exists(root.join(Language::TypeScript.file())).await?, fs_err::tokio::try_exists(root.join(Language::Python.file())).await?) {
                (true, false) => {
                    dependencies(root, &host, "pnpm", &["install", "--frozen-lockfile"], None).await?;
                    None
                }
                (false, true) => {
                    let environment = tempfile::tempdir()?;
                    dependencies(root, &host, "uv", &["sync", "--locked"], Some(environment.path())).await?;
                    host.path = env::join_paths(core::iter::once(environment.path().join("bin")).chain(env::split_paths(&host.path))).map_err(Error::from)?;
                    Some(environment)
                }
                _ => None,
            };
            Ok::<_, CliError>((checkout, host, python))
        }).await?;
        let (written, document) = load(run, &host).await?;
        let declaration = serde_json::from_slice(&written.bytes).map_err(Error::from)?;
        Ok(Prepared { _checkout: checkout, host, document, declaration, _python: python })
    }
}

async fn dependencies(root: &Path, host: &zirbana_deployment::host::Host, program: &'static str, args: &[&str], python: Option<&Path>) -> Result<(), CliError> {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .args(args)
        .env("PATH", &host.path)
        .env_remove(TOKEN)
        .env_remove(zirbana_document::provider::doppler::TOKEN)
        .env_remove(zirbana_document::registry::DOCKER_AUTH_CONFIG)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    python.into_iter().for_each(|directory| {
        command.env("UV_PROJECT_ENVIRONMENT", directory);
    });
    let status = command.status().await?;
    status.success().then_some(()).ok_or_else(|| Error::Dependencies { program, status }.into())
}

async fn retire(run: &mut Run, trusted: &Prepared, environment: &Name, active: &ActivePreview) -> Result<(), CliError> {
    let applied = retire_preview(run, &trusted.document, &trusted.declaration, environment, &trusted.host, active).await.map_err(Error::from)?;
    applied
        .map(|applied| {
            print(&applied)?;
            (!applied.partial()).then_some(()).ok_or_else(|| Error::PartialRetirement.into())
        })
        .transpose()
        .map(drop)
}

fn print(value: &impl Serialize) -> Result<(), CliError> {
    Ok(crate::report::pretty(value, false)?)
}

fn combined(first: Result<(), CliError>, second: Result<(), CliError>) -> Result<(), CliError> {
    match (first, second) {
        (Err(first), Err(second)) => {
            tracing::error!(error = %second, "an independent delivery operation failed");
            Err(first)
        }
        (first, second) => first.and(second),
    }
}
