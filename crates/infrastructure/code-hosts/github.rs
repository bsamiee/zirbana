use core::{error::Error, iter, num::NonZero, time::Duration};
use std::path::Path;

use backon::{ExponentialBuilder, Retryable};
use gix::ObjectId;
use http::{Method, StatusCode, header::LINK};
use jiff::Timestamp;
use parse_net::{link::LinkValue, parse_link};
use secrecy::SecretString;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use serde_with::{As, DisplayFromStr};
use tempfile::TempDir;
use tokio::time::timeout;
use url::Url;
use zirbana_accounts::{
    Provider, ProviderError,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublicationAttempt {
    Initial,
    Recovery,
}

impl PublicationAttempt {
    const fn schedule(self) -> ExponentialBuilder {
        match self {
            Self::Initial => ExponentialBuilder::new().with_max_times(0),
            Self::Recovery => ExponentialBuilder::new().with_max_times(3),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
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

#[derive(Debug, Clone)]
pub struct GitHub {
    client: Client,
    repository: Repository,
}

impl GitHub {
    pub async fn open(client: Client, owner: &str, name: &str) -> Result<Self, GitHubError> { Self::lookup(client, ["repos", owner, name]).await }

    pub async fn by_id(client: Client, id: NonZero<u64>) -> Result<Self, GitHubError> {
        let github = Self::lookup(client, ["repositories", &id.to_string()]).await?;
        github.require_origin(id)?;
        Ok(github)
    }

    async fn lookup<'path>(client: Client, path: impl IntoIterator<Item = &'path str>) -> Result<Self, GitHubError> {
        let repository = get::<Repository>(&client, path).await?;
        Ok(Self { client: client.at(["repositories", &repository.id.to_string()])?, repository })
    }

    #[must_use]
    pub const fn id(&self) -> NonZero<u64> { self.repository.id }

    #[must_use]
    pub fn default_branch(&self) -> &str { &self.repository.default_branch }

    // --- [REVISIONS]

    pub fn commit(&self, sha: &str) -> Result<Commit, GitHubError> { sha.parse().map(|id| Commit { repository: self.id(), id }).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source }) }

    pub async fn checkout(&self, source: Commit, credential: Option<&SecretString>, scratch: &Path) -> Result<TempDir, GitHubError> {
        crate::checkout::create(&self.repository.clone_url, self.own(source)?, credential, scratch).await
    }

    fn require_origin(&self, source_id: NonZero<u64>) -> Result<(), GitHubError> {
        let available = self.id();
        (source_id == available).ok_or(GitHubError::WrongOrigin { source_id, available })
    }

    fn own(&self, source: Commit) -> Result<ObjectId, GitHubError> { self.require_origin(source.repository).map(|()| source.id) }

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
        Ok(self.find(["commits", &commit, "pulls"], &[], merged, |pull| pull.number).await?.map(|pull| pull.number))
    }

    pub async fn workflow_finished(&self, run: NonZero<u64>, attempt: NonZero<u64>) -> Result<bool, GitHubError> {
        #[derive(Deserialize)]
        struct Workflow {
            conclusion: Option<String>,
        }
        Ok(get::<Workflow>(&self.client, ["actions", "runs", &run.to_string(), "attempts", &attempt.to_string()]).await?.conclusion.is_some())
    }

    // --- [PUBLICATIONS]

    #[must_use]
    pub fn fenced<F, E>(self, fence: impl Fn() -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<Box<dyn Error + Send + Sync>>,
    {
        Self { client: self.client.fenced(fence), ..self }
    }

    pub async fn comment(&self, attempt: PublicationAttempt, pull: NonZero<u64>, body: &str) -> Result<NonZero<u64>, GitHubError> {
        #[derive(Deserialize)]
        struct Comment {
            id: NonZero<u64>,
            body: String,
        }
        let number = pull.to_string();
        let path = ["issues", &number, "comments"];
        let recorded = async || {
            let same = |comment: &Comment| comment.body.lines().eq(body.lines());
            Ok(self.find(path, &[], same, |comment| comment.id).await?.map(|comment| comment.id))
        };
        self.publish(attempt, path, recorded, || json!({ "body": body })).await
    }

    pub async fn deployment(&self, attempt: PublicationAttempt, source: Commit, environment: &str, transient: bool, task: Option<&str>) -> Result<NonZero<u64>, GitHubError> {
        #[derive(Deserialize)]
        struct Deployment {
            id: NonZero<u64>,
            sha: String,
            environment: String,
            task: String,
            transient_environment: Option<bool>,
            production_environment: Option<bool>,
        }
        let sha = self.own(source)?.to_string();
        let path = ["deployments"];
        let body = || {
            json!({
                "ref": sha,
                "environment": environment,
                "task": task,
                "auto_merge": false,
                "required_contexts": [],
                "transient_environment": transient,
                "production_environment": !transient,
            })
        };
        let task = match (task, attempt) {
            (Some(task), _) => task,
            (None, PublicationAttempt::Initial) => return self.post(path, body()).await,
            (None, PublicationAttempt::Recovery) => return Err(Provider::Github.refuse(environment, "recovering a deployment requires its original task").into()),
        };
        let query = [("sha", sha.as_str()), ("environment", environment), ("task", task)];
        let same = |held: &Deployment| {
            held.sha == sha
                && held.environment == environment
                && held.task == task
                && held.transient_environment.is_none_or(|value| value == transient)
                && held.production_environment.is_none_or(|value| value != transient)
        };
        let recorded = async || Ok(self.find(path, &query, same, |held| held.id).await?.map(|held| held.id));
        self.publish(attempt, path, recorded, body).await
    }

    pub async fn deployment_status(&self, attempt: PublicationAttempt, deployment: NonZero<u64>, state: DeploymentState, log: Option<&Url>, endpoint: Option<&Url>) -> Result<(), GitHubError> {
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
            let latest = self.find(path, &[], |_: &Status| true, |held| held.id).await?;
            let matches = |wanted: Option<&Url>, held: Option<&str>| wanted.map(Url::as_str) == held.filter(|url| !url.is_empty());
            Ok(latest
                .filter(|latest| latest.state == DeploymentState::Inactive || latest.state == state && matches(log, latest.log_url.as_deref()) && matches(endpoint, latest.environment_url.as_deref()))
                .map(|latest| latest.id))
        };
        self.publish(attempt, path, recorded, || json!({ "state": state, "log_url": log, "environment_url": endpoint, "auto_inactive": false })).await.map(drop)
    }

    pub async fn commit_status(&self, attempt: PublicationAttempt, source: Commit, context: &str, state: CommitState, description: &str, log: &Url) -> Result<(), GitHubError> {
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
            let latest = self.find(["commits", &sha, "statuses"], &[], |status: &Status| status.context.eq_ignore_ascii_case(context), |held| held.id).await?;
            Ok(latest.filter(|held| held.state == state && held.target_url.as_deref() == Some(log.as_str()) && held.description.as_deref() == Some(description)).map(|held| held.id))
        };
        self.publish(attempt, ["statuses", &sha], recorded, || json!({ "state": state, "context": context, "description": description, "target_url": log })).await.map(drop)
    }

    async fn publish<'path>(
        &self,
        attempt: PublicationAttempt,
        path: impl IntoIterator<Item = &'path str>,
        recorded: impl AsyncFn() -> Result<Option<NonZero<u64>>, GitHubError>,
        body: impl FnOnce() -> serde_json::Value,
    ) -> Result<NonZero<u64>, GitHubError> {
        let visible = async |lookup_policy: PublicationAttempt| {
            let lookup = async || recorded().await.transpose().ok_or(());
            let attempts = lookup.retry(lookup_policy.schedule());
            let result = timeout(Duration::from_secs(30), attempts).await.map_err(ProviderError::sdk(Provider::Github, "look up an earlier publication"))?;
            result.ok().transpose()
        };
        match visible(attempt).await? {
            Some(id) => Ok(id),
            None => match self.post(path, body()).await {
                Err(error @ GitHubError::GitHub(ProviderError::Unconfirmed(_))) => visible(PublicationAttempt::Recovery).await.ok().flatten().ok_or(error),
                sent => sent,
            },
        }
    }

    async fn post<'path>(&self, path: impl IntoIterator<Item = &'path str>, body: serde_json::Value) -> Result<NonZero<u64>, GitHubError> {
        let request = self.client.request(Method::POST, path)?.json(&stated(body));
        match self.client.send(request).await.map_err(GitHubError::from).and_then(decode::<Origin>) {
            Ok(receipt) => Ok(receipt.id),
            Err(GitHubError::GitHub(source)) => Err(source.mutation().into()),
            Err(error) => Err(error),
        }
    }

    // --- [PAGINATION]

    async fn find<T: DeserializeOwned, const N: usize>(
        &self,
        path: [&str; N],
        query: &[(&str, &str)],
        matches: impl Fn(&T) -> bool,
        identity: impl Fn(&T) -> NonZero<u64>,
    ) -> Result<Option<T>, GitHubError> {
        const LIMIT: usize = 100;
        let invalid = ProviderError::sdk(Provider::Github, "read the collection");
        let read = async |page: &Page| {
            let request = self.client.request(Method::GET, path)?.query(query).query(&[("per_page", LIMIT), ("page", page.number)]);
            let response = self.client.send(request).await?;
            let next = page.next(&response);
            let rows = decode::<Vec<T>>(response)?;
            Ok::<_, GitHubError>((rows, next?))
        };
        let mut page = Page { number: 1, last: None };
        let mut previous = None;
        loop {
            let (rows, next) = read(&page).await?;
            let first = match rows.first().map(&identity) {
                None if page.number == 1 && next.is_none() => return Ok(None),
                None => return Err(invalid("an advertised page is empty").into()),
                Some(id) if previous == Some(id) => return Err(invalid("a page repeats the preceding results").into()),
                Some(id) => id,
            };
            let count = rows.len();
            match (rows.into_iter().find(&matches), next) {
                (Some(found), _) => return Ok(Some(found)),
                (None, Some(following)) => (page, previous) = (following, Some(first)),
                (None, None) if count == LIMIT && page.last.is_none() => {
                    let number = page.number.checked_add(1).ok_or_else(|| invalid("page number overflow"))?;
                    let (extra, more) = read(&Page { number, last: None }).await?;
                    return match (extra.as_slice(), more) {
                        ([], None) => Ok(None),
                        _ => extra.into_iter().find(&matches).map(Some).ok_or_else(|| invalid("the collection continues without a link").into()),
                    };
                }
                (None, None) => return Ok(None),
            }
        }
    }
}

struct Page {
    number: usize,
    last: Option<usize>,
}

impl Page {
    fn next(&self, response: &Response) -> Result<Option<Self>, ProviderError> {
        let invalid = ProviderError::sdk(Provider::Github, "read the pagination links");
        let follow = |(next, last): (Option<usize>, Option<usize>), link: LinkValue<'_>| {
            let mut relations = link.params().iter().filter(|(name, _)| name.eq_ignore_ascii_case(b"rel"));
            let (Some((_, Some(relation))), None) = (relations.next(), relations.next()) else { return Err(invalid("missing or ambiguous page relation")) };
            let href = core::str::from_utf8(link.target()).map_err(ProviderError::sdk(Provider::Github, "decode the page address"))?;
            let url = response.call.endpoint.join(href).map_err(ProviderError::sdk(Provider::Github, "resolve the page"))?;
            let mut pages = url.query_pairs().filter(|(name, _)| name == "page");
            let (Some((_, value)), None) = (pages.next(), pages.next()) else { return Err(invalid("missing or ambiguous page number")) };
            let number = value.parse::<usize>().map_err(ProviderError::sdk(Provider::Github, "read the page number"))?;
            match relation.as_str() {
                Some("first") if self.number > 1 && number == 1 => Ok((next, last)),
                Some("prev") if self.number > 1 && number == self.number - 1 => Ok((next, last)),
                Some("next") if next.is_none() => Ok((Some(number), last)),
                Some("last") if last.is_none() => Ok((next, Some(number))),
                _ => Err(invalid("ambiguous page relation")),
            }
        };
        let (next, last) = response.headers.get_all(LINK).iter().try_fold((None, None), |pages, header| {
            let links = parse_link(header.as_bytes()).map_err(ProviderError::sdk(Provider::Github, "decode the pagination links"))?;
            (!links.is_empty()).ok_or_else(|| invalid("empty pagination links"))?;
            links.iter().try_fold(pages, follow)
        })?;
        let last = match (self.last, last) {
            (Some(known), Some(end)) if end < known => return Err(invalid("the collection lost pages")),
            (known, stated) => stated.or(known),
        };
        match next {
            Some(number) if number.checked_sub(1) != Some(self.number) || last.is_some_and(|end| end < number) => Err(invalid("the next page repeats or skips results")),
            Some(number) => Ok(Some(Self { number, last })),
            None if last.is_some_and(|end| end != self.number) => Err(invalid("missing next page")),
            None => Ok(None),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn get<'path, T: DeserializeOwned>(client: &Client, path: impl IntoIterator<Item = &'path str>) -> Result<T, GitHubError> { decode(client.send(client.request(Method::GET, path)?).await?) }

fn decode<T: DeserializeOwned>(response: Response) -> Result<T, GitHubError> {
    (!matches!(response.status, StatusCode::ACCEPTED | StatusCode::PARTIAL_CONTENT)).ok_or_else(|| ProviderError::incomplete(Provider::Github, &response.call))?;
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
