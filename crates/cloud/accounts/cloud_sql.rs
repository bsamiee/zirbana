use google_cloud_sql_v1::client::SqlOperationsService;
use google_cloud_sql_v1::model;
use google_cloud_sql_v1::model::operation::SqlOperationStatus;
use itertools::Itertools;
use serde_json::json;

use crate::errors::ProviderError;
use crate::google::{Client, Service, optional};
use crate::provider::{Operation, Progress, Provider};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn progress(client: &Client, project: String, name: &str) -> Result<Progress, ProviderError> {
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

pub fn submitted(project: &str, answer: model::Operation) -> Result<Operation, ProviderError> {
    let missing = || ProviderError::sdk(Provider::Google, "read the Cloud SQL operation")("the answer omitted its name").unconfirmed();
    (!answer.name.is_empty()).ok_or_else(missing).map(|()| Operation::new(Provider::Google, json!((project, Service::Sql, answer.name))))
}
