use core::fmt;

use google_cloud_compute_v1::client::{GlobalOperations, RegionOperations, ZoneOperations};
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::operation::Status;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Client;
use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Location {
    Global,
    Region(String),
    Zone(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Operation {
    pub project: String,
    pub location: Location,
    pub name: String,
}

impl Operation {
    pub fn submitted(project: &str, location: Location, resource: &str, request: Uuid, answer: model::Operation) -> Result<(Self, bool), ProviderError> {
        let missing = || ProviderError::sdk(Provider::Google, "read the Compute Engine operation")(format!("{resource} omitted the operation for request {request}")).unconfirmed();
        answer.client_operation_id.as_deref().is_none_or(|returned| returned == request.to_string()).ok_or_else(missing)?;
        let name = answer.name.clone().filter(|name| !name.is_empty()).ok_or_else(missing)?;
        let answer = answer.to_result().map_err(ProviderError::sdk(Provider::Google, "complete the Compute Engine operation"))?;
        let finished = Self::is_done(answer).map_err(ProviderError::unconfirmed)?;
        Ok((Self { project: project.to_owned(), location, name }, finished))
    }

    pub async fn is_finished(&self, client: &Client) -> Result<bool, ProviderError> {
        let Self { project, location, name } = self;
        let found = match location {
            Location::Zone(zone) => {
                let operations = client.open(async |credentials| ZoneOperations::builder().with_credentials(credentials).build().await).await?;
                operations.get().set_project(project).set_zone(zone).set_operation(name).send().await
            }
            Location::Region(region) => {
                let operations = client.open(async |credentials| RegionOperations::builder().with_credentials(credentials).build().await).await?;
                operations.get().set_project(project).set_region(region).set_operation(name).send().await
            }
            Location::Global => {
                let operations = client.open(async |credentials| GlobalOperations::builder().with_credentials(credentials).build().await).await?;
                operations.get().set_project(project).set_operation(name).send().await
            }
        }
        .map_err(ProviderError::sdk(Provider::Google, "read the Compute Engine operation"))?;
        (found.name.as_deref() == Some(name))
            .ok_or_else(|| ProviderError::sdk(Provider::Google, "identify the Compute Engine operation")(format!("the response did not identify operation {name}")))?;
        Self::is_done(found)
    }

    pub fn is_done(answer: model::Operation) -> Result<bool, ProviderError> {
        let answer = answer.to_result().map_err(ProviderError::sdk(Provider::Google, "complete the Compute Engine operation"))?;
        match answer.status {
            Some(Status::Done) => Ok(true),
            Some(Status::Pending | Status::Running) => Ok(false),
            status =>
                Err(ProviderError::sdk(Provider::Google, "identify the Compute Engine operation state")(format!("{} returned {status:?}", answer.name.as_deref().unwrap_or("unidentified operation")))),
        }
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(&self.name) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn resource_path(link: &str) -> &str {
    ["https://compute.googleapis.com/compute/v1/", "https://www.googleapis.com/compute/v1/"].into_iter().find_map(|prefix| link.strip_prefix(prefix)).unwrap_or(link)
}
