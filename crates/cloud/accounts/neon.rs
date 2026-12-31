use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use derive_more::{Deref, Display};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::errors::ProviderError;
use crate::http::{self, Protocol, Response};
use crate::operations::{Operation, Progress};
use crate::polling::Limits;
use crate::provider::Provider;
use crate::resource::Location;
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Neon;

const LIMITS: Limits = Limits { pauses: Limits { .. }.pauses.with_min_delay(Duration::from_millis(100)), .. };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Debug, Clone, Deref)]
pub struct Client(http::Client);

impl From<http::Client> for Client {
    fn from(api: http::Client) -> Self { Self(api.with_protocol(Protocol { open, is_contended: Some(|error| error.status() == Some(StatusCode::LOCKED)), limits: LIMITS, .. })) }
}

impl Client {
    pub fn connect(key: &str) -> Result<Self, ProviderError> { http::Client::hosted(PROVIDER, "https://console.neon.tech/api/v2/")?.authorized("Bearer", key).map(Self::from) }

    async fn organizations(&self) -> Result<Vec<Organization>, ProviderError> {
        self.cache.get("organizations", async || self.get::<Organizations>(["users", "me", "organizations"], &[]).await.map(|listed| listed.organizations)).await
    }
}

// --- [ANSWERS]

fn open(answer: Response) -> Result<Response, ProviderError> {
    #[derive(Deserialize)]
    struct Frame {
        #[serde(default)]
        pagination: Pagination,
        #[serde(default)]
        operations: Vec<OperationState>,
        #[serde(flatten)]
        members: BTreeMap<String, Value>,
    }
    #[derive(Default, Deserialize)]
    struct Pagination {
        next: Option<String>,
        cursor: Option<String>,
    }
    let answer = answer.accepted()?;
    if answer.body.is_empty() {
        return Ok(answer);
    }
    let Frame { pagination: Pagination { next, cursor }, operations, members } = answer.decode()?;
    let size = answer.call.parameter("limit").and_then(|limit| limit.parse::<usize>().ok());
    let is_full = || members.values().filter_map(Value::as_array).any(|rows| !rows.is_empty() && size.is_none_or(|size| rows.len() == size));
    let next = next.or_else(|| cursor.filter(|_| is_full())).map(|cursor| answer.call.with("cursor", &cursor));
    Ok(Response { next, operation: operations.into_iter().map(Operation::from).collect(), ..answer })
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
    fn from(OperationState { id, project_id, .. }: OperationState) -> Self { Self::new(json!(Receipt { project: project_id, id })) }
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
    pub const fn new(client: Client, id: Option<String>, region: Option<String>) -> Self { Self { client, id, location: Location { region, zone: None } } }

    pub async fn organization(&self) -> Result<Organization, ProviderError> {
        let listed = self.client.organizations().await?;
        PROVIDER.sole("the organizations of the API key", listed, |organization| self.id.as_ref().is_none_or(|id| *id == organization.id))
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

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> {
        let Receipt { project, id } = PROVIDER.decode(receipt)?;
        let answer = self.client.find::<OperationAnswer>(["projects", &project, "operations", &id.to_string()]).await?;
        Ok(answer.map_or(Progress::Expired, |answer| answer.operation.into()))
    }
}
