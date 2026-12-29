use core::{fmt::Display, num::NonZero, str::FromStr};
use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use url::Url;
use zirbana_accounts::http::parse;

use crate::github::{Commit, GitHubError, Revision};

// --- [MODULES] -------------------------------------------------------------------------

pub mod login;
pub mod workflow;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Push { branch: Option<String> },
    PullRequest { number: NonZero<u64> },
    PullRequestTarget { number: NonZero<u64> },
    Schedule,
    WorkflowDispatch,
    Other(String),
}

impl Event {
    #[must_use]
    pub const fn pull(&self) -> Option<NonZero<u64>> {
        match self {
            Self::PullRequest { number } | Self::PullRequestTarget { number } => Some(*number),
            Self::Push { .. } | Self::Schedule | Self::WorkflowDispatch | Self::Other(_) => None,
        }
    }
}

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
        let [server, repository, id] = ["GITHUB_SERVER_URL", "GITHUB_REPOSITORY", "GITHUB_RUN_ID"].try_map(variable::<String>)?;
        let run = Run {
            id: variable("GITHUB_RUN_ID")?,
            attempt: variable("GITHUB_RUN_ATTEMPT")?,
            url: format!("{server}/{repository}/actions/runs/{id}").parse().map_err(|_| GitHubError::Variable("GITHUB_SERVER_URL"))?,
        };
        let sha = variable::<String>("GITHUB_SHA")?;
        let (event, sha) = match variable::<String>("GITHUB_EVENT_NAME")?.as_str() {
            "push" => (Event::Push { branch: variable::<String>("GITHUB_REF")?.strip_prefix("refs/heads/").map(str::to_owned) }, sha),
            "pull_request" => pull_request(|number| Event::PullRequest { number }).await?,
            "pull_request_target" => pull_request(|number| Event::PullRequestTarget { number }).await?,
            "schedule" => (Event::Schedule, sha),
            "workflow_dispatch" => (Event::WorkflowDispatch, sha),
            other => (Event::Other(other.to_owned()), sha),
        };
        Ok(Some(Self { run, event, commit: Commit::new(variable("GITHUB_REPOSITORY_ID")?, &sha)? }))
    }

    // --- [STEP_FILES]

    pub async fn set_output(&self, name: &str, value: &str) -> Result<(), GitHubError> { append("GITHUB_OUTPUT", assignment(name, value)).await }

    pub async fn export(&self, name: &str, value: &str) -> Result<(), GitHubError> { append("GITHUB_ENV", assignment(name, value)).await }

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

async fn pull_request(event: impl FnOnce(NonZero<u64>) -> Event) -> Result<(Event, String), GitHubError> {
    #[derive(Deserialize)]
    struct Payload {
        number: NonZero<u64>,
        pull_request: PullRequest,
    }
    #[derive(Deserialize)]
    struct PullRequest {
        head: Revision,
    }
    let payload = fs_err::tokio::read(variable::<PathBuf>("GITHUB_EVENT_PATH")?).await?;
    let Payload { number, pull_request } = parse(&payload).map_err(GitHubError::Event)?;
    Ok((event(number), pull_request.head.sha))
}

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
