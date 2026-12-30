use core::{fmt::Display, num::NonZero, str::FromStr};
use std::collections::BTreeMap;
use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::AsyncWriteExt;
use url::Url;
use zirbana_accounts::http::parse;

use super::publications::Attempt;
use super::{GitHubError, Revision, commit};
use crate::checkout::Commit;

// --- [MODULES] -------------------------------------------------------------------------

pub mod login;
pub mod workflow;

// --- [VALUES] --------------------------------------------------------------------------

const BRANCHES: &str = "refs/heads/";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [EVENTS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Push { branch: Option<String>, commits: Vec<Commit> },
    PullRequest { number: NonZero<u64> },
    PullRequestTarget { number: NonZero<u64> },
    MergeGroup { base: String },
    Schedule,
    WorkflowDispatch { inputs: BTreeMap<String, String> },
    Other(String),
}

impl Event {
    #[must_use]
    pub const fn pull(&self) -> Option<NonZero<u64>> {
        match self {
            Self::PullRequest { number } | Self::PullRequestTarget { number } => Some(*number),
            Self::Push { .. } | Self::MergeGroup { .. } | Self::Schedule | Self::WorkflowDispatch { .. } | Self::Other(_) => None,
        }
    }

    #[must_use]
    pub const fn commits(&self) -> &[Commit] {
        match self {
            Self::Push { commits, .. } => commits.as_slice(),
            Self::PullRequest { .. } | Self::PullRequestTarget { .. } | Self::MergeGroup { .. } | Self::Schedule | Self::WorkflowDispatch { .. } | Self::Other(_) => &[],
        }
    }
}

#[derive(Deserialize)]
struct Push {
    commits: Vec<Pushed>,
}

#[derive(Deserialize)]
struct Pushed {
    id: String,
}

#[derive(Deserialize)]
struct Pull {
    number: NonZero<u64>,
    #[serde(rename = "pull_request")]
    request: PullRequest,
}

#[derive(Deserialize)]
struct PullRequest {
    head: Revision,
}

#[derive(Deserialize)]
struct Queue {
    merge_group: MergeGroup,
}

#[derive(Deserialize)]
struct MergeGroup {
    base_ref: String,
}

#[derive(Deserialize)]
struct Dispatch {
    inputs: Option<BTreeMap<String, String>>,
}

// --- [JOBS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub id: NonZero<u64>,
    pub attempt: NonZero<u64>,
    pub url: Url,
}

impl Run {
    #[must_use]
    pub fn attempt_url(&self) -> Url {
        let mut url = self.url.clone();
        _ = url.path_segments_mut().map(|mut path| _ = path.extend(["attempts", &self.attempt.to_string()]));
        url
    }

    pub(super) fn has_logged(&self, log: &Url) -> bool { log.as_str().strip_prefix(self.url.as_str()).is_some_and(|rest| matches!(rest.as_bytes(), [] | [b'/', ..])) }
}

impl From<&Run> for Attempt {
    fn from(run: &Run) -> Self {
        match run.attempt.get() {
            1 => Self::First,
            _ => Self::Repeated,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Context {
    pub run: Run,
    pub event: Event,
    pub commit: Commit,
}

impl Context {
    pub const SUMMARY_LIMIT: usize = 1024 * 1024;

    pub async fn current() -> Result<Option<Self>, GitHubError> {
        let Some(_) = env::var_os("GITHUB_ACTIONS") else { return Ok(None) };
        let [server, name, id] = ["GITHUB_SERVER_URL", "GITHUB_REPOSITORY", "GITHUB_RUN_ID"].try_map(variable::<String>)?;
        let run = Run {
            id: variable("GITHUB_RUN_ID")?,
            attempt: variable("GITHUB_RUN_ATTEMPT")?,
            url: format!("{server}/{name}/actions/runs/{id}").parse().map_err(|_| GitHubError::Variable("GITHUB_SERVER_URL"))?,
        };
        let repository = variable("GITHUB_REPOSITORY_ID")?;
        let sha = variable::<String>("GITHUB_SHA")?;
        let (event, sha) = match variable::<String>("GITHUB_EVENT_NAME")?.as_str() {
            "push" => {
                let Push { commits } = payload().await?;
                let commits = commits.iter().map(|pushed| commit(repository, &pushed.id)).collect::<Result<_, _>>()?;
                (Event::Push { branch: variable::<String>("GITHUB_REF")?.strip_prefix(BRANCHES).map(str::to_owned), commits }, sha)
            }
            "pull_request" => {
                let Pull { number, request } = payload().await?;
                (Event::PullRequest { number }, request.head.sha)
            }
            "pull_request_target" => {
                let Pull { number, request } = payload().await?;
                (Event::PullRequestTarget { number }, request.head.sha)
            }
            "merge_group" => {
                let Queue { merge_group: MergeGroup { base_ref } } = payload().await?;
                (Event::MergeGroup { base: base_ref.strip_prefix(BRANCHES).unwrap_or(&base_ref).to_owned() }, sha)
            }
            "schedule" => (Event::Schedule, sha),
            "workflow_dispatch" => {
                let Dispatch { inputs } = payload().await?;
                (Event::WorkflowDispatch { inputs: inputs.unwrap_or_default() }, sha)
            }
            other => (Event::Other(other.to_owned()), sha),
        };
        Ok(Some(Self { run, event, commit: commit(repository, &sha)? }))
    }

    // --- [STEP_FILES]

    pub async fn set_output(&self, name: &str, value: &str) -> Result<(), GitHubError> { append("GITHUB_OUTPUT", assignment(name, value)).await }

    pub async fn export(&self, name: &str, value: &str) -> Result<(), GitHubError> { append("GITHUB_ENV", assignment(name, value)).await }

    pub async fn export_secret(&self, name: &str, secret: &SecretString) -> Result<(), GitHubError> {
        Self::mask(secret)?;
        self.export(name, secret.expose_secret()).await
    }

    pub async fn add_path(&self, folder: &Path) -> Result<(), GitHubError> { append("GITHUB_PATH", folder.display()).await }

    pub async fn summarize(&self, markdown: &str) -> Result<(), GitHubError> { append("GITHUB_STEP_SUMMARY", markdown.trim_end()).await }

    // --- [LOG]

    pub fn mask(secret: &SecretString) -> Result<(), GitHubError> {
        let data = secret.expose_secret().replace('%', "%25").replace('\r', "%0D").replace('\n', "%0A");
        Ok(writeln!(io::stderr(), "::add-mask::{data}")?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn variable<T: FromStr>(name: &'static str) -> Result<T, GitHubError> { env::var(name).ok().and_then(|value| value.parse().ok()).ok_or(GitHubError::Variable(name)) }

async fn payload<T: DeserializeOwned>() -> Result<T, GitHubError> { parse(&fs_err::tokio::read(variable::<PathBuf>("GITHUB_EVENT_PATH")?).await?).map_err(GitHubError::Event) }

async fn append(file: &'static str, line: impl Display) -> Result<(), GitHubError> {
    let mut file = fs_err::tokio::OpenOptions::new().create(true).append(true).open(variable::<PathBuf>(file)?).await?;
    file.write_all(format!("{line}\n").as_bytes()).await?;
    Ok(file.flush().await?)
}

fn assignment(name: &str, value: &str) -> String {
    let longest = value.split(['\r', '\n']).filter(|line| line.starts_with("EOF")).map(str::len).max().unwrap_or_default();
    let delimiter = format!("EOF{}", "_".repeat(longest));
    format!("{name}<<{delimiter}\n{value}\n{delimiter}")
}
