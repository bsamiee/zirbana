use core::{num::NonZero, ops::ControlFlow};

use backon::{ExponentialBuilder, Retryable};
use futures::FutureExt;
use http::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use serde_with::{As, DefaultOnError, DefaultOnNull, NoneAsEmptyString};
use url::Url;
use zirbana_accounts::ProviderError;

use super::api::Listing;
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
    pub async fn begin<Saving, E>(self, save: impl FnOnce(Self) -> Saving) -> Result<Self, E>
    where Saving: Future<Output = Result<(), E>> {
        match self {
            Self::First => save(Self::Repeated).await.map(|()| self),
            Self::Repeated => Ok(self),
        }
    }

    const fn lookups(self) -> ExponentialBuilder {
        let repeats = match self {
            Self::First => 0,
            Self::Repeated => 3,
        };
        ExponentialBuilder::new().with_max_times(repeats)
    }

    pub(super) async fn look_up<T, E, Lookup>(self, lookup: impl Fn() -> Lookup) -> Result<Option<T>, E>
    where Lookup: Future<Output = Result<Option<T>, E>> {
        (|| lookup().map(|found| found.transpose().ok_or(()))).retry(self.lookups()).await.ok().transpose()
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

#[derive(Deserialize, derive_more::IntoIterator)]
struct CheckRuns {
    check_runs: Vec<CheckRun>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl GitHub {
    pub const COMMENT_LIMIT: usize = 65_536;
    pub const DESCRIPTION_LIMIT: usize = 140;

    // --- [COMMENTS]

    pub async fn comment(&self, attempt: Attempt, pull: NonZero<u64>, body: &str) -> Result<Comment, GitHubError> {
        let number = pull.to_string();
        let path = ["issues", &number, "comments"];
        let same_text = |comment: Comment| match comment {
            comment if comment.body.lines().eq(body.lines()) => ControlFlow::Break(Some(comment)),
            _ => ControlFlow::Continue(()),
        };
        self.publish::<Vec<_>>(attempt, Listing { path: &path, .. }, same_text, &path, &json!({ "body": body })).await
    }

    pub async fn edit_comment(&self, comment: NonZero<u64>, body: &str) -> Result<Comment, GitHubError> { self.revise(&["issues", "comments", &comment.to_string()], &json!({ "body": body })).await }

    // --- [COMMIT_STATUSES]

    pub async fn commit_status(&self, attempt: Attempt, commit: Commit, status: &CommitStatus) -> Result<(), GitHubError> {
        let sha = self.sha(commit)?;
        let same_status = |latest: CommitStatus| match latest {
            other if !other.context.eq_ignore_ascii_case(&status.context) => ControlFlow::Continue(()),
            latest => ControlFlow::Break(((latest.state, &latest.description, &latest.log) == (status.state, &status.description, &status.log)).then_some(latest)),
        };
        let listing = Listing { path: &["commits", &sha, "statuses"], .. };
        self.publish::<Vec<_>>(attempt, listing, same_status, &["statuses", &sha], status).await.map(drop)
    }

    // --- [CHECKS]

    pub async fn check(&self, attempt: Attempt, commit: Commit, check: &Check) -> Result<NonZero<u64>, GitHubError> {
        let sha = self.sha(commit)?;
        let same_id = |run: CheckRun| match run {
            run if run.external_id.as_ref() == Some(&check.external_id) => ControlFlow::Break(Some(run)),
            _ => ControlFlow::Continue(()),
        };
        let listing = Listing { path: &["commits", &sha, "check-runs"], filters: &[("check_name", check.name.as_str()), ("filter", "all")] };
        let CheckRun { id, .. } = match self.recorded::<CheckRuns>(attempt, listing, &same_id).await? {
            Some(CheckRun { id, .. }) => self.revise(&["check-runs", &id.to_string()], check).await?,
            None => self.create::<CheckRuns>(listing, &same_id, &["check-runs"], &NewCheck { head_sha: &sha, check }).await?,
        };
        Ok(id)
    }

    // --- [RECOVERY]

    pub(super) async fn publish<Page>(
        &self,
        attempt: Attempt,
        listing: Listing<'_>,
        select: impl Fn(Page::Item) -> ControlFlow<Option<Page::Item>>,
        path: &[&str],
        body: &impl Serialize,
    ) -> Result<Page::Item, GitHubError>
    where
        Page: DeserializeOwned + IntoIterator<Item: DeserializeOwned>,
    {
        match self.recorded::<Page>(attempt, listing, &select).await? {
            Some(record) => Ok(record),
            None => self.create::<Page>(listing, &select, path, body).await,
        }
    }

    async fn recorded<Page>(&self, attempt: Attempt, listing: Listing<'_>, select: &impl Fn(Page::Item) -> ControlFlow<Option<Page::Item>>) -> Result<Option<Page::Item>, ProviderError>
    where Page: DeserializeOwned + IntoIterator {
        attempt.look_up(|| self.api.find::<Page>(listing, select)).await
    }

    async fn create<Page>(&self, listing: Listing<'_>, select: &impl Fn(Page::Item) -> ControlFlow<Option<Page::Item>>, path: &[&str], body: &impl Serialize) -> Result<Page::Item, GitHubError>
    where Page: DeserializeOwned + IntoIterator<Item: DeserializeOwned> {
        match self.api.write(Method::POST, path, body).await {
            Err(error @ ProviderError::Unconfirmed(_)) => self.recorded::<Page>(Attempt::Repeated, listing, select).await.ok().flatten().ok_or_else(|| error.into()),
            answer => Ok(answer?),
        }
    }

    async fn revise<T: DeserializeOwned>(&self, path: &[&str], body: &impl Serialize) -> Result<T, GitHubError> {
        let write = || self.api.write(Method::PATCH, path, body);
        Ok(write.retry(Attempt::Repeated.lookups()).when(|error| matches!(error, ProviderError::Unconfirmed(_))).await?)
    }
}
