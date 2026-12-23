use google_cloud_compute_v1::client::{GlobalOperations, RegionOperations, ZoneOperations};
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::operation::Status;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::errors::ProviderError;
use crate::google::{Client, optional};
use crate::provider::{Operation, Progress, Provider};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Location {
    Global,
    Region(String),
    Zone(String),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let (project, location, name) = operation.receipt::<(String, Location, String)>(PROVIDER)?;
        let found = match location {
            Location::Zone(zone) => {
                let operations = self.open(async |credentials| ZoneOperations::builder().with_credentials(credentials).build().await).await?;
                operations.get().set_project(project).set_zone(zone).set_operation(name.as_str()).send().await
            }
            Location::Region(region) => {
                let operations = self.open(async |credentials| RegionOperations::builder().with_credentials(credentials).build().await).await?;
                operations.get().set_project(project).set_region(region).set_operation(name.as_str()).send().await
            }
            Location::Global => {
                let operations = self.open(async |credentials| GlobalOperations::builder().with_credentials(credentials).build().await).await?;
                operations.get().set_project(project).set_operation(name.as_str()).send().await
            }
        };
        match optional(found, "read the Compute Engine operation")? {
            None => Ok(Progress::Expired),
            Some(answer) if answer.name.as_deref() == Some(name.as_str()) => progress(answer),
            Some(answer) => Err(ProviderError::sdk(PROVIDER, "identify the Compute Engine operation")(format!("requested {name}, received {:?}", answer.name))),
        }
    }
}

pub fn submitted(project: &str, location: &Location, answer: model::Operation) -> Result<Operation, ProviderError> {
    let answer = answer.to_result().map_err(ProviderError::sdk(PROVIDER, "complete the Compute Engine operation"))?;
    let named = answer.name.filter(|name| !name.is_empty());
    let name = named.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the Compute Engine operation")("the answer omitted its name").unconfirmed())?;
    Ok(Operation::new(PROVIDER, json!((project, location, name))))
}

fn progress(answer: model::Operation) -> Result<Progress, ProviderError> {
    let answer = answer.to_result().map_err(ProviderError::sdk(PROVIDER, "complete the Compute Engine operation"))?;
    match answer.status {
        Some(Status::Done) => Ok(Progress::Finished),
        Some(Status::Pending | Status::Running) => Ok(Progress::Pending),
        status => Err(ProviderError::sdk(PROVIDER, "read the Compute Engine operation")(format!("its status is {status:?}"))),
    }
}

#[must_use]
pub fn resource_path(link: &str) -> &str {
    ["https://compute.googleapis.com/compute/v1/", "https://www.googleapis.com/compute/v1/"].into_iter().find_map(|prefix| link.strip_prefix(prefix)).unwrap_or(link)
}
