use core::{future::ready, num::NonZero};

use backon::{ExponentialBuilder, Retryable};
use futures::TryStreamExt;
use http::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use serde_with::{As, DefaultOnError, DefaultOnNull, NoneAsEmptyString};
use url::Url;
use zirbana_accounts::ProviderError;

use super::{GitHub, GitHubError};
use crate::checkout::Commit;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Attempt {
    First,
    Repeated,
}

impl Attempt {
    const fn lookups(self) -> ExponentialBuilder {
        let repeats = match self {
            Self::First => 0,
            Self::Repeated => 3,
        };
        ExponentialBuilder::new().with_max_times(repeats)
    }

    pub(super) async fn look_up<T, E>(self, lookup: impl AsyncFn() -> Result<Option<T>, E>) -> Result<Option<T>, E> {
        (async || lookup().await.transpose().ok_or(())).retry(self.lookups()).await.ok().transpose()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Publication<T = ()> {
    Pending(Attempt),
    Published(T),
}

impl<T: Clone> Publication<T> {
    pub async fn publish<E: From<GitHubError>>(&self, save: impl AsyncFn(Self) -> Result<(), E>, post: impl AsyncFnOnce(Attempt) -> Result<T, GitHubError>) -> Result<T, E> {
        let attempt = match self {
            Self::Published(published) => return Ok(published.clone()),
            Self::Pending(attempt) => *attempt,
        };
        if attempt == Attempt::First {
            save(Self::Pending(Attempt::Repeated)).await?;
        }
        let published = post(attempt).await?;
        save(Self::Published(published.clone())).await.map(|()| published)
    }
}

// --- [COMMENTS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Comment {
    pub id: NonZero<u64>,
    #[serde(rename = "html_url")]
    pub url: Url,
    pub body: String,
}

// --- [COMMIT_STATUSES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommitState {
    Pending,
    Success,
    Failure,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitStatus {
    pub context: String,
    pub state: CommitState,
    #[serde(default, with = "As::<DefaultOnNull>")]
    pub description: String = String::new(),
    #[serde(rename = "target_url", default, with = "As::<DefaultOnError<NoneAsEmptyString>>")]
    pub log: Option<Url> = None,
}

// --- [CHECKS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub external_id: String,
    #[serde(flatten)]
    pub state: CheckState,
    #[serde(rename = "details_url", skip_serializing_if = "Option::is_none")]
    pub log: Option<Url> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<CheckOutput> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "conclusion", rename_all = "snake_case")]
pub enum CheckState {
    Queued,
    InProgress,
    Completed(Conclusion),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Conclusion {
    ActionRequired,
    Cancelled,
    Failure,
    Neutral,
    Skipped,
    Success,
    TimedOut,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckOutput {
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String> = None,
}

#[derive(Serialize)]
struct NewCheck<'check> {
    head_sha: &'check str,
    #[serde(flatten)]
    check: &'check Check,
}

#[derive(Deserialize)]
struct CheckRun {
    id: NonZero<u64>,
    external_id: Option<String>,
}

#[derive(Deserialize)]
struct CheckRuns {
    check_runs: Vec<CheckRun>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl GitHub {
    pub const COMMENT_LIMIT: usize = 65_536;
    pub const DESCRIPTION_LIMIT: usize = 140;

    // --- [COMMENTS]

    pub async fn comment(&self, attempt: Attempt, pull: NonZero<u64>, body: &str) -> Result<Comment, GitHubError> {
        let path = ["issues", &pull.to_string(), "comments"];
        let same_text = async || self.api.rows::<Comment>(path, []).try_filter(|comment| ready(comment.body.lines().eq(body.lines()))).try_next().await;
        self.publish(attempt, same_text, &path, &json!({ "body": body })).await
    }

    pub async fn edit_comment(&self, comment: NonZero<u64>, body: &str) -> Result<Comment, GitHubError> { self.revise(&["issues", "comments", &comment.to_string()], &json!({ "body": body })).await }

    // --- [COMMIT_STATUSES]

    pub async fn commit_status(&self, attempt: Attempt, commit: Commit, status: &CommitStatus) -> Result<(), GitHubError> {
        let sha = self.own(commit)?.to_string();
        let same_status = async || {
            let latest = self.api.rows::<CommitStatus>(["commits", &sha, "statuses"], []).try_filter(|other| ready(other.context.eq_ignore_ascii_case(&status.context))).try_next().await?;
            Ok::<_, ProviderError>(latest.filter(|latest| (latest.state, &latest.description, &latest.log) == (status.state, &status.description, &status.log)))
        };
        self.publish(attempt, same_status, &["statuses", &sha], status).await.map(drop)
    }

    // --- [CHECKS]

    pub async fn check(&self, attempt: Attempt, commit: Commit, check: &Check) -> Result<NonZero<u64>, GitHubError> {
        let sha = self.own(commit)?.to_string();
        let same_id = async || {
            let runs = self.api.pages(["commits", &sha, "check-runs"], [("check_name", check.name.as_str()), ("filter", "all")], |page: CheckRuns| page.check_runs);
            runs.try_filter(|run| ready(run.external_id.as_ref() == Some(&check.external_id))).try_next().await
        };
        let CheckRun { id, .. } = match attempt.look_up(&same_id).await? {
            Some(CheckRun { id, .. }) => self.revise(&["check-runs", &id.to_string()], check).await?,
            None => self.create(same_id, &["check-runs"], &NewCheck { head_sha: &sha, check }).await?,
        };
        Ok(id)
    }

    // --- [RECOVERY]

    pub(super) async fn publish<T: DeserializeOwned>(
        &self,
        attempt: Attempt,
        recorded: impl AsyncFn() -> Result<Option<T>, ProviderError>,
        path: &[&str],
        body: &impl Serialize,
    ) -> Result<T, GitHubError> {
        match attempt.look_up(&recorded).await? {
            Some(record) => Ok(record),
            None => self.create(recorded, path, body).await,
        }
    }

    async fn create<T: DeserializeOwned>(&self, recorded: impl AsyncFn() -> Result<Option<T>, ProviderError>, path: &[&str], body: &impl Serialize) -> Result<T, GitHubError> {
        match self.api.write(Method::POST, path.iter().copied(), body).await {
            Err(error @ ProviderError::Unconfirmed(_)) => Attempt::Repeated.look_up(recorded).await.ok().flatten().ok_or_else(|| error.into()),
            answer => Ok(answer?),
        }
    }

    async fn revise<T: DeserializeOwned>(&self, path: &[&str], body: &impl Serialize) -> Result<T, GitHubError> {
        let write = || self.api.write(Method::PATCH, path.iter().copied(), body);
        Ok(write.retry(Attempt::Repeated.lookups()).when(|error| matches!(error, ProviderError::Unconfirmed(_))).await?)
    }
}
