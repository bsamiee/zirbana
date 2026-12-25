use aws_sdk_route53::Client;
use aws_sdk_route53::types::{ChangeInfo, ChangeStatus};
use aws_types::SdkConfig;

use crate::aws::read_error;
use crate::errors::{ProviderError, present};
use crate::provider::{Operation, Progress, Provider};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn progress(config: &SdkConfig, change: &str) -> Result<Progress, ProviderError> {
    let answer = present(Client::new(config).get_change().id(change).send().await.map_err(read_error("read the Route 53 change")))?;
    match answer.map(|answer| answer.change_info.map(|info| info.status)) {
        None => Ok(Progress::Expired),
        Some(Some(ChangeStatus::Insync)) => Ok(Progress::Finished),
        Some(Some(ChangeStatus::Pending)) => Ok(Progress::Pending { after: None }),
        Some(status) => Err(ProviderError::sdk(Provider::Aws, "read the Route 53 change")(format!("{change} reported {status:?}"))),
    }
}

#[must_use]
pub fn submitted(change: &ChangeInfo) -> Operation { Operation::new(Provider::Aws, change.id().into()) }
