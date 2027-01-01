use core::time::Duration;
use std::collections::BTreeMap;

use async_trait::async_trait;
use derive_more::Display;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::errors::{ProviderError, Status};
use crate::http::{Client, Protocol, Response};
use crate::operations::{Operation, Progress};
use crate::polling::Limits;
use crate::provider::Provider;
use crate::resource::Location;
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

pub const PROVIDER: Provider = Provider::Neon;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROGRESS]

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

#[derive(Deserialize)]
struct OperationState {
    id: Uuid,
    project_id: String,
    action: String,
    status: OperationStatus,
    error: Option<String>,
}

impl From<OperationState> for Operation {
    fn from(OperationState { id, project_id, .. }: OperationState) -> Self { Self::new(format!("projects/{project_id}/operations/{id}")) }
}

#[derive(Deserialize)]
struct OperationAnswer {
    operation: OperationState,
}

impl From<OperationAnswer> for Progress {
    fn from(OperationAnswer { operation: OperationState { id, action, status, error, .. } }: OperationAnswer) -> Self {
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
    pub fn connect(key: &str, region: Option<&str>) -> Result<Self, ProviderError> {
        let client = Client::hosted(PROVIDER, "https://console.neon.tech/api/v2/")?.authorized("Bearer", key)?;
        Ok(Self { location: Location { region: region.map(str::to_owned), .. }, ..client.into() })
    }

    pub async fn organization(&self) -> Result<Organization, ProviderError> {
        let listed = self.organizations().await?;
        PROVIDER.sole("the organizations of the API key", listed, |organization| self.id.as_ref().is_none_or(|id| *id == organization.id))
    }

    async fn organizations(&self) -> Result<Vec<Organization>, ProviderError> {
        let list = async || self.client.get::<Organizations>(["users", "me", "organizations"], &[]).await.map(|listed| listed.organizations);
        self.client.cache.get("organizations", list).await
    }
}

impl From<Client> for Account {
    fn from(client: Client) -> Self {
        let limits = Limits { pauses: Limits { .. }.pauses.with_min_delay(Duration::from_millis(100)), .. };
        Self { client: client.with_protocol(Protocol { open, limits, .. }), id: None, location: Location { .. } }
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { PROVIDER }
    fn location(&self) -> &Location { &self.location }
    fn limits(&self) -> Limits { self.client.limits() }
    async fn account(&self) -> Result<Option<String>, ProviderError> { self.organization().await.map(|organization| Some(organization.id)) }

    async fn reaches(&self, account: &str) -> Result<bool, ProviderError> {
        Ok(self.id.as_deref().is_none_or(|declared| declared == account) && self.organizations().await?.iter().any(|organization| organization.id == account))
    }

    async fn progress(&self, receipt: &Value) -> Result<Progress, ProviderError> { self.client.progress::<OperationAnswer>(receipt).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    let answer = answer.accepted_or(|answer| match answer.status {
        StatusCode::PRECONDITION_FAILED => Status::Unsupported.into(),
        _ => answer.answer(),
    })?;
    if answer.body.is_empty() {
        return Ok(answer);
    }
    let Frame { pagination: Pagination { next, cursor }, operations, members } = answer.decode()?;
    let size = answer.call.parameter("limit").and_then(|limit| limit.parse::<usize>().ok());
    let is_full = || members.values().filter_map(Value::as_array).any(|rows| !rows.is_empty() && size.is_none_or(|size| rows.len() == size));
    let next = next.or_else(|| cursor.filter(|_| is_full())).map(|cursor| answer.call.with("cursor", &cursor));
    Ok(Response { next, operation: operations.into_iter().map(Operation::from).collect(), ..answer })
}
