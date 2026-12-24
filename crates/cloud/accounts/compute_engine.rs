use google_cloud_compute_v1::client::{GlobalOperations, RegionOperations, ZoneOperations};
use google_cloud_compute_v1::model;
use google_cloud_compute_v1::model::operation::Status;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::errors::ProviderError;
use crate::google::{Client, Service, optional};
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

pub(crate) async fn progress(client: &Client, project: String, location: Location, name: &str) -> Result<Progress, ProviderError> {
    let found = match location {
        Location::Zone(zone) => {
            let operations = client.open(ZoneOperations::builder()).await?;
            operations.get().set_project(project).set_zone(zone).set_operation(name).send().await
        }
        Location::Region(region) => {
            let operations = client.open(RegionOperations::builder()).await?;
            operations.get().set_project(project).set_region(region).set_operation(name).send().await
        }
        Location::Global => {
            let operations = client.open(GlobalOperations::builder()).await?;
            operations.get().set_project(project).set_operation(name).send().await
        }
    };
    let Some(answer) = optional(found, "read the Compute Engine operation")? else { return Ok(Progress::Expired) };
    let answer = match answer.to_result() {
        Ok(answer) => answer,
        Err(failure) => return Ok(Progress::Failed { reason: failure.to_string() }),
    };
    match answer.status {
        _ if answer.name.as_deref() != Some(name) => Err(ProviderError::sdk(PROVIDER, "identify the Compute Engine operation")(format!("requested {name}, received {:?}", answer.name))),
        Some(Status::Done) => Ok(Progress::Finished),
        Some(Status::Pending | Status::Running) => Ok(Progress::Pending { after: None }),
        status => Err(ProviderError::sdk(PROVIDER, "read the Compute Engine operation")(format!("its status is {status:?}"))),
    }
}

pub fn submitted(project: &str, location: &Location, answer: model::Operation) -> Result<Operation, ProviderError> {
    let answer = answer.to_result().map_err(ProviderError::sdk(PROVIDER, "complete the Compute Engine operation"))?;
    let named = answer.name.filter(|name| !name.is_empty());
    let name = named.ok_or_else(|| ProviderError::sdk(PROVIDER, "read the Compute Engine operation")("the answer omitted its name").unconfirmed())?;
    Ok(Operation::new(PROVIDER, json!((project, Service::Compute(location.clone()), name))))
}

#[must_use]
pub fn resource_path(link: &str) -> &str {
    ["https://compute.googleapis.com/compute/v1/", "https://www.googleapis.com/compute/v1/"].into_iter().find_map(|prefix| link.strip_prefix(prefix)).unwrap_or(link)
}
