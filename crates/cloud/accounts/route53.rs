use aws_sdk_route53::Client;
use aws_sdk_route53::operation::get_change::GetChangeError;
use aws_sdk_route53::types::{ChangeInfo, ChangeStatus};
use aws_types::SdkConfig;

use crate::aws::read_error;
use crate::errors::ProviderError;
use crate::provider::{Operation, Progress, Provider};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn progress(config: &SdkConfig, change: &str) -> Result<Progress, ProviderError> {
    let answer = match Client::new(config).get_change().id(change).send().await {
        Err(source) if source.as_service_error().is_some_and(GetChangeError::is_no_such_change) => return Ok(Progress::Expired),
        answer => answer.map_err(read_error("read the Route 53 change"))?,
    };
    match answer.change_info().map(ChangeInfo::status) {
        Some(ChangeStatus::Insync) => Ok(Progress::Finished),
        Some(ChangeStatus::Pending) => Ok(Progress::Pending { after: None }),
        status => Err(ProviderError::sdk(Provider::Aws, "read the Route 53 change")(format!("{change} reported {status:?}"))),
    }
}

#[must_use]
pub fn submitted(change: &ChangeInfo) -> Operation { Operation::new(Provider::Aws, change.id().into()) }
