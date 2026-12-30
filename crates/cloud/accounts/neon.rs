use core::{num::NonZero, time::Duration};

use async_trait::async_trait;
use derive_more::{Deref, Display, From};
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::errors::{ProviderError, present};
use crate::http::{self, Response, pages};
use crate::operations::{Operation, OperationReceipt, Progress};
use crate::polling::{Limits, uncontended};
use crate::provider::Provider;
use crate::resource::Location;
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Neon;

const LIMITS: Limits = Limits { pauses: Limits { .. }.pauses.with_min_delay(Duration::from_millis(100)), .. };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Deref, From)]
pub struct Client(http::Client);

impl Client {
    pub fn connect(key: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://console.neon.tech/api/v2/")?.authorized("Bearer", key).map(Self) }

    pub async fn organizations(&self) -> Result<Vec<Organization>, ProviderError> {
        self.cache.get("organizations", async || self.get::<Organizations>(["users", "me", "organizations"], &[]).await.map(|listed| listed.organizations)).await
    }

    pub fn rows<'client, 'path, 'query, Page, Row>(
        &'client self,
        path: impl IntoIterator<Item = &'path str>,
        query: impl IntoIterator<Item = (&'query str, &'query str)>,
        size: NonZero<usize>,
        read: fn(Page) -> Vec<Row>,
    ) -> BoxStream<'client, Result<Row, ProviderError>>
    where
        Page: DeserializeOwned + 'static,
        Row: Send + 'static,
    {
        let first = self.url(path).map(|mut url| {
            url.query_pairs_mut().extend_pairs(query).append_pair("limit", &size.to_string());
            url
        });
        stream::iter([first]).map_ok(move |first| pages(PROVIDER, String::new(), move |cursor| self.page(first.clone(), cursor, size, read))).try_flatten().boxed()
    }

    async fn page<Page, Row>(&self, first: Url, cursor: String, size: NonZero<usize>, read: fn(Page) -> Vec<Row>) -> Result<(Vec<Row>, Result<Option<String>, ProviderError>), ProviderError>
    where Page: DeserializeOwned {
        let position = Some(("cursor", cursor)).filter(|(_, cursor)| !cursor.is_empty());
        let Listing { content, pagination: Pagination { next, cursor } } = self.send(self.to(Method::GET, first.as_str())?.query(position.as_slice())).await?.decode()?;
        let rows = read(content);
        let next = next.or_else(|| cursor.filter(|_| rows.len() == size.get()));
        Ok((rows, Ok(next)))
    }

    pub async fn change<T>(&self, method: Method, path: &[&str], body: &(impl Serialize + Sync)) -> Result<Started<T>, ProviderError>
    where T: DeserializeOwned {
        self.unlocked(method, path, Some(body)).await?.decode().map_err(ProviderError::mutation)
    }

    pub async fn delete(&self, path: &[&str]) -> Result<Option<Operation>, ProviderError> {
        let answer = present(self.unlocked(Method::DELETE, path, None::<&()>).await)?.filter(|answer| answer.status != StatusCode::NO_CONTENT);
        let started = answer.map(Response::decode::<Started<()>>).transpose().map_err(ProviderError::mutation)?;
        Ok(started.and_then(|started| started.operation))
    }

    async fn unlocked(&self, method: Method, path: &[&str], body: Option<&(impl Serialize + Sync)>) -> Result<Response, ProviderError> {
        let send = || {
            let request = self.request(method.clone(), path.iter().copied()).map(|request| body.into_iter().fold(request, RequestBuilder::json));
            async { self.send(request?).await.and_then(Response::accepted).map_err(ProviderError::mutation) }
        };
        uncontended(LIMITS, |error| error.status() == Some(StatusCode::LOCKED), send).await
    }
}

// --- [RESPONSES]

#[derive(Debug, Deserialize)]
#[serde(from = "Answer<T>", bound(deserialize = "T: DeserializeOwned"))]
pub struct Started<T> {
    pub content: T,
    pub operation: Option<Operation>,
}

impl<T> From<Answer<T>> for Started<T> {
    fn from(Answer { content, operations }: Answer<T>) -> Self { Self { content, operation: Operation::collect(operations.into_iter().map(Operation::from)) } }
}

#[derive(Deserialize)]
struct Answer<T> {
    #[serde(flatten)]
    content: T,
    #[serde(default)]
    operations: Vec<OperationState>,
}

#[derive(Deserialize)]
struct Listing<T> {
    #[serde(flatten)]
    content: T,
    #[serde(default)]
    pagination: Pagination,
}

#[derive(Default, Deserialize)]
struct Pagination {
    next: Option<String>,
    cursor: Option<String>,
}

// --- [PROGRESS]

#[derive(Serialize, Deserialize)]
struct Receipt {
    project: String,
    id: Uuid,
}

#[derive(Deserialize)]
struct OperationState {
    id: Uuid,
    project_id: String,
    action: String,
    status: OperationStatus,
    error: Option<String>,
}

#[derive(Deserialize)]
struct OperationAnswer {
    operation: OperationState,
}

#[derive(Deserialize, Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum OperationStatus {
    Scheduling,
    Running,
    Cancelling,
    Finished,
    Skipped,
    Failed,
    Error,
    Cancelled,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

impl From<OperationState> for Operation {
    fn from(OperationState { id, project_id, .. }: OperationState) -> Self { Self::new(PROVIDER, json!(Receipt { project: project_id, id })) }
}

impl From<OperationState> for Progress {
    fn from(OperationState { id, action, status, error, .. }: OperationState) -> Self {
        match status {
            OperationStatus::Scheduling | OperationStatus::Running | OperationStatus::Cancelling => Self::Pending { after: None },
            OperationStatus::Finished | OperationStatus::Skipped => Self::Finished,
            OperationStatus::Failed | OperationStatus::Error | OperationStatus::Cancelled =>
                Self::Failed { reason: format!("{action} {id} ended as {status}{}", error.map_or_default(|error| format!(": {error}"))) },
            OperationStatus::Other(status) => Self::unrecognized(PROVIDER, format_args!("{action} {id}"), status),
        }
    }
}

// --- [ACCOUNTS]

#[derive(Deserialize)]
struct Organizations {
    organizations: Vec<Organization>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Display)]
#[display("{name} ({id})")]
pub struct Organization {
    pub id: String,
    pub name: String,
    pub plan: Plan,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Plan {
    Free,
    Launch,
    Scale,
    #[serde(untagged)]
    #[display("{_0}")]
    Other(String),
}

#[derive(Debug, Clone)]
pub struct Account {
    pub client: Client,
    pub id: Option<String>,
    pub location: Location,
}

impl Account {
    #[must_use]
    pub const fn new(client: Client, id: Option<String>, region: Option<String>) -> Self { Self { client, id, location: Location { region, zone: None } } }

    pub async fn organization(&self) -> Result<Organization, ProviderError> {
        let listed = self.client.organizations().await?;
        let selected = listed.iter().filter(|organization| self.id.as_ref().is_none_or(|id| *id == organization.id)).exactly_one().ok().cloned();
        selected.ok_or_else(|| {
            let reason = match self.id {
                Some(_) => "the declared organization is not among them",
                None => "the request needs one of them. State its ID",
            };
            PROVIDER.refuse(format_args!("the organizations [{}] of the API key", listed.iter().format(", ")), reason)
        })
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    fn limits(&self) -> Limits { LIMITS }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.organization().await.map(|organization| Some(organization.id)) }

    async fn reaches(&self, account: &str) -> Result<bool, ProviderError> {
        Ok(self.id.as_deref().is_none_or(|declared| declared == account) && self.client.organizations().await?.iter().any(|organization| organization.id == account))
    }

    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        let Receipt { project, id } = receipt.decode(PROVIDER)?;
        let answer = self.client.find::<OperationAnswer>(["projects", &project, "operations", &id.to_string()]).await?;
        Ok(answer.map_or(Progress::Expired, |answer| answer.operation.into()))
    }
}
