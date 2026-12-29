use core::{error::Error, future::ready, iter, num::NonZero, pin::pin, time::Duration};
use std::{env, path::Path};

use backon::{ExponentialBuilder, Retryable};
use futures::{Stream, TryStreamExt, stream};
use gix::ObjectId;
use http::{Method, StatusCode, header::LINK};
use jiff::Timestamp;
use parse_net::{link::LinkValue, parse_link};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use serde_with::{As, DisplayFromStr};
use tempfile::TempDir;
use tokio::time::timeout;
use url::Url;
use zirbana_accounts::{
    Provider, ProviderError,
    http::{Client, Response, omit_nulls},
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

impl Commit {
    pub(crate) fn new(repository: NonZero<u64>, sha: &str) -> Result<Self, GitHubError> {
        sha.parse().map(|id| Self { repository, id }).map_err(|source| GitHubError::Commit { sha: sha.to_owned(), source })
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Comment {
    pub id: NonZero<u64>,
    #[serde(rename = "html_url")]
    pub url: Url,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PublicationAttempt {
    Initial,
    Recovery,
}

impl PublicationAttempt {
    pub async fn begin<E>(self, save: impl AsyncFnOnce(Self) -> Result<(), E>) -> Result<Self, E> {
        match self {
            Self::Initial => save(Self::Recovery).await.map(|()| self),
            Self::Recovery => Ok(self),
        }
    }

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
    #[error("`{0}` of this Actions job is missing or malformed")]
    Variable(&'static str),
    #[error("the payload of this Actions event is unreadable")]
    Event(#[source] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct GitHub {
    client: Client,
    repository: Repository,
}

impl GitHub {
    pub const COMMENT_LIMIT: usize = 65_536;

    pub fn client(token: Option<&SecretString>) -> Result<Client, ProviderError> {
        let address = env::var("GITHUB_API_URL").ok().filter(|address| !address.is_empty());
        let client = Client::hosted(Provider::Github, address.as_deref().unwrap_or("https://api.github.com"))?;
        match token {
            Some(token) => client.authorized("Bearer", token.expose_secret()),
            None => Ok(client),
        }
    }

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

    pub fn commit(&self, sha: &str) -> Result<Commit, GitHubError> { Commit::new(self.id(), sha) }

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
        Ok(self.find(["commits", &commit, "pulls"], &[], merged).await?.map(|pull| pull.content.number))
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

    pub async fn comment(&self, attempt: PublicationAttempt, pull: NonZero<u64>, body: &str) -> Result<Comment, GitHubError> {
        #[derive(Deserialize)]
        struct Posted {
            body: String,
            html_url: Url,
        }
        let number = pull.to_string();
        let path = ["issues", &number, "comments"];
        let recorded = async || {
            let same = |posted: &Posted| posted.body.lines().eq(body.lines());
            Ok(self.find(path, &[], same).await?.map(|Row { id, content }| Comment { id, url: content.html_url }))
        };
        self.publish(attempt, path, recorded, || json!({ "body": body })).await
    }

    pub async fn deployment(&self, attempt: PublicationAttempt, source: Commit, environment: &str, transient: bool, task: Option<&str>) -> Result<NonZero<u64>, GitHubError> {
        #[derive(Deserialize)]
        struct Deployment {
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
            (None, PublicationAttempt::Initial) => return self.post::<Origin>(path, body()).await.map(|created| created.id),
            (None, PublicationAttempt::Recovery) => return Err(Provider::Github.refuse(environment, "recovering a deployment requires its original task").into()),
        };
        let query = [("sha", sha.as_str()), ("environment", environment), ("task", task)];
        let same = |deployment: &Deployment| {
            deployment.sha == sha
                && deployment.environment == environment
                && deployment.task == task
                && deployment.transient_environment.is_none_or(|value| value == transient)
                && deployment.production_environment.is_none_or(|value| value != transient)
        };
        let recorded = async || Ok(self.find(path, &query, same).await?.map(|row| Origin { id: row.id }));
        self.publish(attempt, path, recorded, body).await.map(|created| created.id)
    }

    pub async fn deployment_status(&self, attempt: PublicationAttempt, deployment: NonZero<u64>, state: DeploymentState, log: Option<&Url>, endpoint: Option<&Url>) -> Result<(), GitHubError> {
        #[derive(Deserialize)]
        struct Status {
            state: DeploymentState,
            log_url: Option<String>,
            environment_url: Option<String>,
        }
        let id = deployment.to_string();
        let path = ["deployments", &id, "statuses"];
        let recorded = async || {
            let latest = self.find(path, &[], |_: &Status| true).await?;
            let is_linked = |url: Option<&Url>, reported: Option<&str>| url.map(Url::as_str) == reported.filter(|reported| !reported.is_empty());
            let same = |status: &Status| {
                status.state == DeploymentState::Inactive || status.state == state && is_linked(log, status.log_url.as_deref()) && is_linked(endpoint, status.environment_url.as_deref())
            };
            Ok(latest.filter(|latest| same(&latest.content)).map(|latest| Origin { id: latest.id }))
        };
        self.publish(attempt, path, recorded, || json!({ "state": state, "log_url": log, "environment_url": endpoint, "auto_inactive": false })).await.map(drop)
    }

    pub async fn commit_status(&self, attempt: PublicationAttempt, source: Commit, context: &str, state: CommitState, description: &str, log: &Url) -> Result<(), GitHubError> {
        #[derive(Deserialize)]
        struct Status {
            context: String,
            state: CommitState,
            description: Option<String>,
            target_url: Option<String>,
        }
        let sha = self.own(source)?.to_string();
        let recorded = async || {
            let latest = self.find(["commits", &sha, "statuses"], &[], |status: &Status| status.context.eq_ignore_ascii_case(context)).await?;
            let same = |status: &Status| status.state == state && status.target_url.as_deref() == Some(log.as_str()) && status.description.as_deref() == Some(description);
            Ok(latest.filter(|latest| same(&latest.content)).map(|latest| Origin { id: latest.id }))
        };
        self.publish(attempt, ["statuses", &sha], recorded, || json!({ "state": state, "context": context, "description": description, "target_url": log })).await.map(drop)
    }

    async fn publish<'path, T: DeserializeOwned>(
        &self,
        attempt: PublicationAttempt,
        path: impl IntoIterator<Item = &'path str>,
        recorded: impl AsyncFn() -> Result<Option<T>, GitHubError>,
        body: impl FnOnce() -> serde_json::Value,
    ) -> Result<T, GitHubError> {
        let visible = async |lookup_policy: PublicationAttempt| {
            let lookup = async || recorded().await.transpose().ok_or(());
            let attempts = lookup.retry(lookup_policy.schedule());
            let result = timeout(Duration::from_secs(30), attempts).await.map_err(ProviderError::sdk(Provider::Github, "look up an earlier publication"))?;
            result.ok().transpose()
        };
        match visible(attempt).await? {
            Some(publication) => Ok(publication),
            None => match self.post(path, body()).await {
                Err(error @ GitHubError::GitHub(ProviderError::Unconfirmed(_))) => visible(PublicationAttempt::Recovery).await.ok().flatten().ok_or(error),
                sent => sent,
            },
        }
    }

    async fn post<'path, T: DeserializeOwned>(&self, path: impl IntoIterator<Item = &'path str>, body: serde_json::Value) -> Result<T, GitHubError> {
        let request = self.client.request(Method::POST, path)?.json(&omit_nulls(body));
        self.client.send(request).await.map_err(GitHubError::from).and_then(decode).map_err(|error| match error {
            GitHubError::GitHub(source) => source.mutation().into(),
            error => error,
        })
    }

    // --- [PAGINATION]

    async fn find<T: DeserializeOwned, const N: usize>(&self, path: [&str; N], query: &[(&str, &str)], matches: impl Fn(&T) -> bool) -> Result<Option<Row<T>>, GitHubError> {
        let mut rows = pin!(self.rows::<T, N>(path, query).try_filter(|row| ready(matches(&row.content))));
        rows.try_next().await
    }

    fn rows<T: DeserializeOwned, const N: usize>(&self, path: [&str; N], query: &[(&str, &str)]) -> impl Stream<Item = Result<Row<T>, GitHubError>> {
        const LIMIT: usize = 100;
        let first = Ok::<_, ProviderError>(Some(Page { number: 1, last: None, position: Position::First }));
        let pages = stream::try_unfold((first, (self, path, query)), async |(page, (github, segments, filters))| {
            let Some(page) = page? else { return Ok(None) };
            let request = github.client.request(Method::GET, segments)?.query(filters).query(&[("per_page", LIMIT), ("page", page.number)]);
            let response = github.client.send(request).await?;
            let links = page.links(&response);
            let rows = decode::<Vec<Row<T>>>(response)?;
            let following = page.following(links?, rows.first().map(|row| row.id), rows.len() == LIMIT)?;
            Ok::<_, GitHubError>(Some((stream::iter(rows.into_iter().map(Ok::<_, GitHubError>)), (following, (github, segments, filters)))))
        });
        pages.try_flatten()
    }
}

#[derive(Debug, Deserialize)]
struct Row<T> {
    id: NonZero<u64>,
    #[serde(flatten)]
    content: T,
}

#[derive(Debug, Clone, Copy)]
struct Page {
    number: usize,
    last: Option<usize>,
    position: Position,
}

#[derive(Debug, Clone, Copy)]
enum Position {
    First,
    Linked { preceding: NonZero<u64> },
    Unlinked { preceding: NonZero<u64> },
}

impl Page {
    fn links(&self, response: &Response) -> Result<(Option<usize>, Option<usize>), ProviderError> {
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
        match (next, last.or(self.last)) {
            (_, Some(end)) if self.last.is_some_and(|known| end < known) => Err(invalid("the collection lost pages")),
            (Some(number), end) if number.checked_sub(1) != Some(self.number) || end.is_some_and(|end| end < number) => Err(invalid("the next page repeats or skips results")),
            (None, Some(end)) if end != self.number => Err(invalid("missing next page")),
            links => Ok(links),
        }
    }

    fn following(&self, (next, last): (Option<usize>, Option<usize>), first: Option<NonZero<u64>>, is_full: bool) -> Result<Result<Option<Self>, ProviderError>, ProviderError> {
        let invalid = ProviderError::sdk(Provider::Github, "read the collection");
        match (self.position, first, next) {
            (Position::First | Position::Unlinked { .. }, None, None) => Ok(Ok(None)),
            (_, None, _) => Err(invalid("an advertised page is empty")),
            (Position::Linked { preceding } | Position::Unlinked { preceding }, Some(id), _) if id == preceding => Err(invalid("a page repeats the preceding results")),
            (Position::Unlinked { .. }, Some(_), _) => Ok(Err(invalid("the collection continues without a link"))),
            (_, Some(preceding), Some(number)) => Ok(Ok(Some(Self { number, last, position: Position::Linked { preceding } }))),
            (_, Some(preceding), None) if is_full && last.is_none() => Ok(Ok(Some(Self { number: self.number.saturating_add(1), last, position: Position::Unlinked { preceding } }))),
            (_, Some(_), None) => Ok(Ok(None)),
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
