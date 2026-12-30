use async_trait::async_trait;

use super::Project;
use crate::errors::ProviderError;
use crate::operations::Operation;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Mutation: Sized + Send {
    async fn submit(self, project: &Project) -> Result<Operation, ProviderError>;
}

macro_rules! mutations {
    (|$held:ident, $project:ident| $scoped:expr, $client:ty, $api:expr, $service:expr, $contended:expr, $($call:ident $request:ty),+) => {$(
        #[::async_trait::async_trait]
        impl $crate::google::Mutation for $request {
            async fn submit($held, $project: &$crate::google::Project) -> Result<$crate::Operation, $crate::ProviderError> {
                let service = $service;
                let (client, request) = ($project.client.open(<$client>::builder()).await?, $scoped);
                let send = async || {
                    let call = client.$call().with_request(request.clone());
                    let sent = ::google_cloud_gax::options::RequestOptionsBuilder::with_idempotency(call, false).send().await;
                    sent.map_err($crate::google::write_error(concat!("call ", $api, ".", stringify!($call))))
                };
                $project.submitted(&service, Box::pin($crate::uncontended($crate::Scope::limits($project), $contended, send)).await?.name)
            }
        }
    )+};
}

#[cfg(feature = "google-compute")]
pub(super) use mutations;

#[cfg(feature = "google-filestore")]
mutations!(
    |self, project| self,
    google_cloud_filestore_v1::client::CloudFilestoreManager,
    "file.projects.locations",
    super::Service::Filestore,
    |_| false,
    create_instance google_cloud_filestore_v1::model::CreateInstanceRequest,
    create_snapshot google_cloud_filestore_v1::model::CreateSnapshotRequest,
    delete_instance google_cloud_filestore_v1::model::DeleteInstanceRequest,
    delete_snapshot google_cloud_filestore_v1::model::DeleteSnapshotRequest,
    update_instance google_cloud_filestore_v1::model::UpdateInstanceRequest,
    update_snapshot google_cloud_filestore_v1::model::UpdateSnapshotRequest
);

#[cfg(feature = "google-sql")]
mutations!(
    |self, project| self.set_project(&project.id),
    google_cloud_sql_v1::client::SqlInstancesService,
    "sqladmin.instances",
    super::Service::Sql,
    is_operation_in_progress,
    clone google_cloud_sql_v1::model::SqlInstancesCloneRequest,
    delete google_cloud_sql_v1::model::SqlInstancesDeleteRequest,
    insert google_cloud_sql_v1::model::SqlInstancesInsertRequest,
    patch google_cloud_sql_v1::model::SqlInstancesPatchRequest,
    restore_backup google_cloud_sql_v1::model::SqlInstancesRestoreBackupRequest,
    update google_cloud_sql_v1::model::SqlInstancesUpdateRequest
);

#[cfg(feature = "google-sql")]
mutations!(
    |self, project| self.set_project(&project.id),
    google_cloud_sql_v1::client::SqlUsersService,
    "sqladmin.users",
    super::Service::Sql,
    is_operation_in_progress,
    update google_cloud_sql_v1::model::SqlUsersUpdateRequest
);

// --- [OPERATIONS] ----------------------------------------------------------------------

#[cfg(feature = "google-sql")]
fn is_operation_in_progress(error: &ProviderError) -> bool { super::reasons(error).any(|reason| reason == "operationInProgress") }
