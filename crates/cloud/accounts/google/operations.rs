use core::fmt::Debug;

use google_cloud_gax::error::Error;
use serde::{Deserialize, Serialize};

#[cfg(feature = "google-compute")]
use super::compute_engine;
use super::{Client, PROVIDER, Project, optional};
use crate::errors::ProviderError;
use crate::operations::{Operation, Progress};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Service {
    #[cfg(feature = "google-compute")]
    Compute(compute_engine::Location),
    #[cfg(feature = "google-dns")]
    Dns { zone: String },
    #[cfg(feature = "google-dns")]
    ManagedZone { zone: String },
    #[cfg(feature = "google-filestore")]
    Filestore,
    #[cfg(feature = "google-sql")]
    Sql,
}

impl Service {
    #[cfg_attr(not(any(feature = "google-compute", feature = "google-dns", feature = "google-sql")), expect(unused_variables, reason = "The name of a Filestore operation already holds its project"))]
    pub(super) async fn progress(self, client: &Client, project: String, name: &str) -> Result<Progress, ProviderError> {
        match self {
            #[cfg(feature = "google-compute")]
            Self::Compute(location) => {
                use google_cloud_compute_v1::model::operation::Status;
                let found = compute_engine::operation(client, project, location, name).await?;
                let found = found.map(|operation| operation.to_result().map(|operation| operation.status).map_err(|failure| failure.to_string()));
                progress("read the Compute Engine operation", name, found, &Some(Status::Done), &[Some(Status::Pending), Some(Status::Running)])
            }
            #[cfg(feature = "google-dns")]
            Self::Dns { zone } => {
                use google_cloud_dns_v1::model::change::Status;
                let changes = client.open(google_cloud_dns_v1::client::Changes::builder()).await?;
                let found = changes.get().set_project(project).set_managed_zone(zone).set_change_id(name).send().await;
                progress("read the Cloud DNS change", name, found.map(|change| Ok(change.status)), &Some(Status::Done), &[Some(Status::Pending)])
            }
            #[cfg(feature = "google-dns")]
            Self::ManagedZone { zone } => {
                use google_cloud_dns_v1::model::operation::Status;
                let operations = client.open(google_cloud_dns_v1::client::ManagedZoneOperations::builder()).await?;
                let found = operations.get().set_project(project).set_managed_zone(zone).set_operation(name).send().await;
                progress("read the Cloud DNS zone operation", name, found.map(|operation| Ok(operation.status)), &Some(Status::Done), &[Some(Status::Pending)])
            }
            #[cfg(feature = "google-filestore")]
            Self::Filestore => {
                use google_cloud_gax::error::rpc::Code;
                let filestore = client.open(google_cloud_filestore_v1::client::CloudFilestoreManager::builder()).await?;
                let found = filestore.get_operation().set_name(name).send().await;
                let found = found.map(|operation| operation.error().map_or(Ok(operation.done), |failure| Err(format!("{}: {}", Code::from(failure.code), failure.message))));
                progress("read the Filestore operation", name, found, &true, &[false])
            }
            #[cfg(feature = "google-sql")]
            Self::Sql => {
                use google_cloud_sql_v1::model::operation::SqlOperationStatus;
                let operations = client.open(google_cloud_sql_v1::client::SqlOperationsService::builder()).await?;
                let found = operations.get().set_project(project).set_operation(name).send().await.map(|operation| {
                    let problems = operation.error.into_iter().flat_map(|problems| problems.errors).map(|problem| format!("{}: {}", problem.code, problem.message)).collect::<Vec<_>>();
                    if problems.is_empty() { Ok(operation.status) } else { Err(problems.join(", ")) }
                });
                progress("read the Cloud SQL operation", name, found, &SqlOperationStatus::Done, &[SqlOperationStatus::Pending, SqlOperationStatus::Running])
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Project {
    pub fn submitted(&self, service: &Service, name: impl Into<Option<String>>) -> Result<Operation, ProviderError> {
        let missing = || ProviderError::sdk(PROVIDER, "follow the operation")("the answer omitted its name").unconfirmed();
        name.into().filter(|name| !name.is_empty()).map(|name| Operation::new(PROVIDER, serde_json::json!((&self.id, service, name)))).ok_or_else(missing)
    }
}

fn progress<Status>(reading: &'static str, name: &str, found: Result<Result<Status, String>, Error>, done: &Status, underway: &[Status]) -> Result<Progress, ProviderError>
where Status: Debug + PartialEq {
    match optional(found, reading)? {
        None => Ok(Progress::Expired),
        Some(Err(reason)) => Ok(Progress::Failed { reason }),
        Some(Ok(status)) if status == *done => Ok(Progress::Finished),
        Some(Ok(status)) if underway.contains(&status) => Ok(Progress::Pending { after: None }),
        Some(Ok(status)) => Ok(Progress::unrecognized(PROVIDER, name, format_args!("{status:?}"))),
    }
}
