use core::error;
use std::sync::OnceLock;

use aws_config::BehaviorVersion;
use aws_sdk_sts::config::{Credentials, Region};
use aws_sdk_sts::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_http_client::tls::Provider::Rustls;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_types::SdkConfig;
use aws_types::sdk_config::SharedHttpClient;
use reqwest::StatusCode;

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws-pricing")]
mod pricing;

#[cfg(feature = "aws-pricing")]
pub use pricing::products;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct AccessKey<'credential> {
    pub id: &'credential str,
    pub secret: &'credential str,
    pub session_token: Option<&'credential str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCOUNTS]

pub async fn connect(key: Option<AccessKey<'_>>, region: Option<&str>) -> SdkConfig {
    let builder = aws_config::defaults(BehaviorVersion::latest()).http_client(http_client());
    let builder = match region {
        Some(region) => builder.region(Region::new(region.to_owned())),
        None => builder,
    };
    match key {
        Some(AccessKey { id, secret, session_token }) => builder.credentials_provider(Credentials::new(id, secret, session_token.map(str::to_owned), None, "configured")),
        None => builder,
    }
    .load()
    .await
}

#[must_use]
pub fn home_region(region: &str) -> &'static str {
    [("cn-", "cn-northwest-1"), ("eusc-", "eusc-de-east-1"), ("us-gov-", "us-gov-west-1")].into_iter().find(|(partition, _)| region.starts_with(partition)).map_or("us-east-1", |(_, home)| home)
}

fn http_client() -> SharedHttpClient {
    static CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    CLIENT.get_or_init(|| aws_smithy_http_client::Builder::new().tls_provider(Rustls(CryptoMode::AwsLc)).build_https()).clone()
}

pub async fn account_id(config: &SdkConfig) -> Result<String, ProviderError> {
    let caller = aws_sdk_sts::Client::new(config).get_caller_identity().send().await.map_err(read_error("identify the AWS account"))?;
    caller.account.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::sdk(Provider::Aws, "identify the AWS account")("the caller identity omitted the account ID"))
}

// --- [FAILURES]

pub fn read_error<E>(operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let code = source.as_service_error().and_then(ProvideErrorMetadata::code);
        let status = match code {
            Some("AuthFailure" | "InvalidClientTokenId" | "UnrecognizedClientException" | "ExpiredToken" | "ExpiredTokenException") => Some(StatusCode::UNAUTHORIZED),
            Some("UnauthorizedOperation" | "AccessDenied" | "AccessDeniedException") => Some(StatusCode::FORBIDDEN),
            _ => source.raw_response().and_then(|response| StatusCode::from_u16(response.status().as_u16()).ok()),
        };
        ProviderError::Sdk { provider: Provider::Aws, operation, status, code: code.map(str::to_owned), source: Box::new(source) }
    }
}

pub fn write_error<E>(operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let rejected = matches!(source, SdkError::ConstructionFailure(_))
            || matches!(
                source.as_service_error().and_then(ProvideErrorMetadata::code),
                Some("InsufficientInstanceCapacity" | "InstanceLimitExceeded" | "VcpuLimitExceeded" | "InsufficientFreeAddressesInSubnet")
            );
        let error = read_error(operation)(source);
        if rejected { error } else { error.mutation() }
    }
}
