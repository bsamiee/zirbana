use async_trait::async_trait;
use google_cloud_gax::options::RequestOptionsBuilder;
use google_cloud_sql_v1::client::{SqlInstancesService, SqlOperationsService};
use google_cloud_sql_v1::model;
use google_cloud_sql_v1::model::operation::SqlOperationStatus;
use itertools::Itertools;

use crate::errors::ProviderError;
use crate::google::{Client, Project, Service, optional, submitted, write_error};
use crate::provider::{Operation, Progress, Provider};

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Mutation: Sized + Send {
    async fn submit(self, project: &Project) -> Result<Operation, ProviderError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn progress(client: &Client, project: &str, name: &str) -> Result<Progress, ProviderError> {
    let operations = client.open(SqlOperationsService::builder()).await?;
    match optional(operations.get().set_project(project).set_operation(name).send().await, "read the Cloud SQL operation")? {
        None => Ok(Progress::Expired),
        Some(model::Operation { error: Some(problems), .. }) if !problems.errors.is_empty() =>
            Ok(Progress::Failed { reason: problems.errors.iter().map(|problem| format!("{}: {}", problem.code, problem.message)).join(", ") }),
        Some(answer) => match answer.status {
            SqlOperationStatus::Done => Ok(Progress::Finished),
            SqlOperationStatus::Pending | SqlOperationStatus::Running => Ok(Progress::Pending { after: None }),
            status => Err(ProviderError::sdk(Provider::Google, "read the Cloud SQL operation")(format!("the status of {name} is {status:?}"))),
        },
    }
}

macro_rules! mutation {
    ($($call:ident $request:ident),+) => {$(
        #[async_trait]
        impl Mutation for model::$request {
            async fn submit(self, project: &Project) -> Result<Operation, ProviderError> {
                let call = project.client.open(SqlInstancesService::builder()).await?.$call().with_request(self.set_project(&project.id)).with_idempotency(false);
                submitted(&project.id, &Service::Sql, Some(call.send().await.map_err(write_error(concat!("call sqladmin.instances.", stringify!($call))))?.name))
            }
        }
    )+};
}

mutation!(
    clone SqlInstancesCloneRequest,
    delete SqlInstancesDeleteRequest,
    insert SqlInstancesInsertRequest,
    patch SqlInstancesPatchRequest,
    restore_backup SqlInstancesRestoreBackupRequest,
    update SqlInstancesUpdateRequest
);
