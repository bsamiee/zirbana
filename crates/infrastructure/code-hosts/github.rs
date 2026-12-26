use core::{iter, num::NonZero};
use std::path::Path;

use gix::ObjectId;
use http::{Method, StatusCode, header::LINK};
use jiff::Timestamp;
use secrecy::SecretString;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use serde_with::{As, DisplayFromStr};
use tempfile::TempDir;
use url::Url;
use zirbana_accounts::{
    ProviderError,
    http::{Client, Response, stated},
};
use zirbana_terminal::process::CommandError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    pub repository: NonZero<u64>,
    #[serde(rename = "commit", with = "As::<DisplayFromStr>")]
    pub id: ObjectId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Origin {
    pub id: NonZero<u64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Revision {
    #[serde(rename = "ref")]
    pub branch: String,
    pub sha: String,
    #[serde(rename = "repo")]
    pub repository: Option<Origin>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequest {
    pub merged: bool,
    #[serde(rename = "state", deserialize_with = "is_open")]
    pub is_open: bool,
    #[serde(rename = "merge_commit_sha")]
    pub merge: Option<String>,
    #[serde(rename = "created_at")]
    pub created: Timestamp,
    pub base: Revision,
    pub head: Revision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeploymentState {
    Queued,
    Pending,
    InProgress,
    Success,
    Failure,
    Error,
    Inactive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommitState {
    Pending,
    Success,
    Failure,
    Error,
}

#[derive(Debug, Deserialize)]
struct Repository {
    id: NonZero<u64>,
    default_branch: String,
    clone_url: Url,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GitHubError {
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error("the origin remote must identify a GitHub owner and repository")]
    Origin,
    #[error(transparent)]
    GitHub(#[from] ProviderError),
    #[error("GitHub takes no further requests from this caller until {until}")]
    Limited { until: Timestamp, source: ProviderError },
    #[error("the commit {sha} has an invalid object ID")]
    Commit { sha: String, source: gix::Error },
    #[error("source belongs to repository {source_id}, but the selected repository is {available}")]
    WrongOrigin { source_id: NonZero<u64>, available: NonZero<u64> },
    #[error("Git could not check out {commit}")]
    Clone { commit: ObjectId, source: CommandError },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug)]
pub struct GitHub {
    client: Client,
    repository: Repository,
}

impl GitHub {
    pub async fn open(client: Client, owner: &str, name: &str) -> Result<Self, GitHubError> { Self::lookup(client, ["repos", owner, name]).await }

    pub async fn by_id(client: Client, id: NonZero<u64>) -> Result<Self, GitHubError> { Self::lookup(client, ["repositories", id.to_string().as_str()]).await }

    async fn lookup<'path>(client: Client, path: impl IntoIterator<Item = &'path str>) -> Result<Self, GitHubError> {
        let repository = get::<Repository>(&client, path).await?;
        Ok(Self { client: client.at(["repositories", &repository.id.to_string()])?, repository })
    }

    #[must_use]
    pub const fn id(&self) -> NonZero<u64> { self.repository.id }

    #[must_use]
    pub fn default_branch(&self) -> &str { &self.repository.default_branch }

    pub async fn head(&self, branch: &str) -> Result<Commit, GitHubError> {
        #[derive(Deserialize)]
        struct Reference {
            object: Object,
        }
        #[derive(Deserialize)]
        struct Object {
            sha: String,
        }
        let Reference { object } = get(&self.client, iter::chain(["git", "ref", "heads"], branch.split('/'))).await?;
        self.commit(&object.sha)
    }

    pub async fn pull(&self, number: NonZero<u64>) -> Result<PullRequest, GitHubError> { get(&self.client, ["pulls", &number.to_string()]).await }

    pub async fn merged_pull(&self, source: Commit, branch: &str) -> Result<Option<NonZero<u64>>, GitHubError> {
        #[derive(Deserialize)]
        struct Associated {
            number: NonZero<u64>,
            base: Revision,
            merge_commit_sha: Option<String>,
            merged_at: Option<Timestamp>,
        }
        let commit = self.own(source)?.to_string();
        let merged = |pull: &Associated| pull.merged_at.is_some() && pull.base.branch == branch && pull.merge_commit_sha.as_deref() == Some(commit.as_str());
        Ok(self.find(["commits", &commit, "pulls"], merged).await?.map(|pull| pull.number))
    }

    pub async fn comment(&self, pull: NonZero<u64>, body: &str) -> Result<NonZero<u64>, GitHubError> {
        #[derive(Deserialize)]
        struct Comment {
            id: NonZero<u64>,
            body: Option<String>,
        }
        let number = pull.to_string();
        let path = ["issues", &number, "comments"];
        let recorded = async || {
            let same = |comment: &Comment| comment.body.as_deref().is_some_and(|text| text.lines().eq(body.lines()));
            Ok(self.find(path, same).await?.map(|comment| comment.id))
        };
        self.publish(path, recorded, || json!({ "body": body })).await
    }

    pub async fn deployment(&self, source: Commit, environment: &str, transient: bool, task: Option<&str>) -> Result<NonZero<u64>, GitHubError> {
        let sha = self.own(source)?.to_string();
        let recorded = async || match task {
            Some(task) => {
                let request = self.client.request(Method::GET, ["deployments"])?.query(&[("sha", sha.as_str()), ("environment", environment), ("task", task), ("per_page", "1")]);
                Ok(decode::<Vec<Origin>>(self.client.send(request).await?)?.first().map(|deployment| deployment.id))
            }
            None => Ok(None),
        };
        self.publish(["deployments"], recorded, || {
            json!({
                "ref": sha,
                "environment": environment,
                "task": task,
                "auto_merge": false,
                "required_contexts": [],
                "transient_environment": transient,
                "production_environment": !transient,
            })
        })
        .await
    }

    pub async fn deployment_status(&self, deployment: NonZero<u64>, state: DeploymentState, log: Option<&Url>, endpoint: Option<&Url>) -> Result<(), GitHubError> {
        #[derive(Deserialize)]
        struct Status {
            id: NonZero<u64>,
            state: DeploymentState,
            log_url: Option<String>,
            environment_url: Option<String>,
        }
        let id = deployment.to_string();
        let path = ["deployments", &id, "statuses"];
        let recorded = async || {
            let request = self.client.request(Method::GET, path)?.query(&[("per_page", 1)]);
            let matches = |wanted: Option<&Url>, held: Option<&str>| wanted.is_none_or(|url| Some(url.as_str()) == held);
            Ok(decode::<Vec<Status>>(self.client.send(request).await?)?
                .first()
                .filter(|latest| latest.state == DeploymentState::Inactive || latest.state == state && matches(log, latest.log_url.as_deref()) && matches(endpoint, latest.environment_url.as_deref()))
                .map(|latest| latest.id))
        };
        self.publish(path, recorded, || json!({ "state": state, "log_url": log, "environment_url": endpoint, "auto_inactive": false })).await.map(drop)
    }

    pub async fn commit_status(&self, source: Commit, context: &str, state: CommitState, description: &str, log: &Url) -> Result<(), GitHubError> {
        #[derive(Deserialize)]
        struct Status {
            id: NonZero<u64>,
            context: String,
            state: CommitState,
            description: Option<String>,
            target_url: Option<String>,
        }
        let sha = self.own(source)?.to_string();
        let recorded = async || {
            let latest = self.find(["commits", &sha, "statuses"], |status: &Status| status.context.eq_ignore_ascii_case(context)).await?;
            Ok(latest.filter(|held| held.state == state && held.target_url.as_deref() == Some(log.as_str()) && held.description.as_deref() == Some(description)).map(|held| held.id))
        };
        self.publish(["statuses", &sha], recorded, || json!({ "state": state, "context": context, "description": description, "target_url": log })).await.map(drop)
    }

    async fn find<T: DeserializeOwned, const N: usize>(&self, path: [&str; N], matches: impl Fn(&T) -> bool) -> Result<Option<T>, GitHubError> {
        let mut page = 1_u64;
        loop {
            let request = self.client.request(Method::GET, path)?.query(&[("per_page", 100), ("page", page)]);
            let response = self.client.send(request).await?;
            let more = response.headers.get_all(LINK).iter().any(|link| link.to_str().is_ok_and(|value| value.contains("rel=\"next\"")));
            match decode::<Vec<T>>(response)?.into_iter().find(&matches) {
                None if more => page += 1,
                found => break Ok(found),
            }
        }
    }

    pub async fn workflow_finished(&self, run: NonZero<u64>, attempt: NonZero<u64>) -> Result<bool, GitHubError> {
        #[derive(Deserialize)]
        struct Workflow {
            conclusion: Option<String>,
        }
        Ok(get::<Workflow>(&self.client, ["actions", "runs", &run.to_string(), "attempts", &attempt.to_string()]).await?.conclusion.is_some())
    }

    async fn publish<'path>(
        &self,
        path: impl IntoIterator<Item = &'path str>,
        recorded: impl AsyncFn() -> Result<Option<NonZero<u64>>, GitHubError>,
        body: impl FnOnce() -> serde_json::Value,
    ) -> Result<NonZero<u64>, GitHubError> {
        match recorded().await? {
            Some(id) => Ok(id),
            None => {
                let request = self.client.request(Method::POST, path)?.json(&stated(body()));
                match self.client.send(request).await.map_err(GitHubError::from).and_then(decode::<Origin>) {
                    Ok(receipt) => Ok(receipt.id),
                    Err(GitHubError::GitHub(source)) => match source.mutation() {
                        error @ ProviderError::Unconfirmed(_) => recorded().await.ok().flatten().ok_or_else(|| error.into()),
                        error => Err(error.into()),
                    },
                    Err(error) => Err(error),
                }
            }
        }
    }

    pub fn commit(&self, sha: &str) -> Result<Commit, GitHubError> { sha.parse().map(|id| Commit { repository: self.id(), id }).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source }) }

    pub async fn checkout(&self, source: Commit, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
        crate::checkout::create(&self.repository.clone_url, self.own(source)?, credential, scratch).await
    }

    fn own(&self, source: Commit) -> Result<ObjectId, GitHubError> {
        let available = self.id();
        (source.repository == available).then_some(source.id).ok_or(GitHubError::WrongOrigin { source_id: source.repository, available })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn get<'path, T: DeserializeOwned>(client: &Client, path: impl IntoIterator<Item = &'path str>) -> Result<T, GitHubError> { decode(client.send(client.request(Method::GET, path)?).await?) }

fn decode<T: DeserializeOwned>(response: Response) -> Result<T, GitHubError> {
    let header = |name: &str| response.headers.get(name)?.to_str().ok()?.parse::<i64>().ok();
    let reset = header("x-ratelimit-remaining").filter(|left| *left == 0).and_then(|_| Timestamp::from_second(header("x-ratelimit-reset")?).ok());
    response.decode().map_err(|source| {
        let until = source.retry_after().and_then(|after| Timestamp::now().checked_add(after).ok()).or(reset);
        match (source.status(), until) {
            (Some(StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS), Some(until)) => GitHubError::Limited { until, source },
            _ => source.into(),
        }
    })
}

fn is_open<'de, D: serde::Deserializer<'de>>(state: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum State {
        Open,
        Closed,
    }
    State::deserialize(state).map(|state| matches!(state, State::Open))
}
