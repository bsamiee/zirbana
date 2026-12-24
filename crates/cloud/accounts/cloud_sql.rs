use futures::future::BoxFuture;
use google_cloud_gax::error::Error;
use google_cloud_sql_v1::client::{SqlInstancesService, SqlOperationsService};
use google_cloud_sql_v1::model;
use google_cloud_sql_v1::model::operation::SqlOperationStatus;
use itertools::Itertools;

use crate::errors::ProviderError;
use crate::google::{Client, Project, Service, optional, submitted, write_error};
use crate::provider::{Operation, Progress, Provider};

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

pub async fn submit(project: &Project, operation: &'static str, call: impl FnOnce(SqlInstancesService) -> BoxFuture<'static, Result<model::Operation, Error>>) -> Result<Operation, ProviderError> {
    let client = project.client.open(SqlInstancesService::builder()).await?;
    submitted(&project.id, &Service::Sql, Some(call(client).await.map_err(write_error(operation))?.name))
}
