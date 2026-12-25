use google_cloud_dns_v1::client::Changes;
use google_cloud_dns_v1::model::Change;
use google_cloud_dns_v1::model::change::Status;

use crate::errors::ProviderError;
use crate::google::{self, Client, Project, Service, optional};
use crate::provider::{Operation, Progress, Provider};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn progress(client: &Client, project: &str, zone: &str, change: &str) -> Result<Progress, ProviderError> {
    let answer = client.open(Changes::builder()).await?.get().set_project(project).set_managed_zone(zone).set_change_id(change).send().await;
    match optional(answer, "read the Cloud DNS change")?.map(|change| change.status) {
        None => Ok(Progress::Expired),
        Some(Some(Status::Done)) => Ok(Progress::Finished),
        Some(Some(Status::Pending)) => Ok(Progress::Pending { after: None }),
        Some(status) => Err(ProviderError::sdk(Provider::Google, "read the Cloud DNS change")(format!("{change} reported {status:?}"))),
    }
}

pub fn submitted(project: &Project, zone: &str, change: Change) -> Result<Operation, ProviderError> { google::submitted(&project.id, &Service::Dns { zone: zone.to_owned() }, change.id) }
