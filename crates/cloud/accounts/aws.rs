use core::{error, iter};
use std::path::Path;

use async_trait::async_trait;
use aws_config::BehaviorVersion;
use aws_config::meta::region::RegionProviderChain;
use aws_config::provider_config::ProviderConfig;
use aws_config::sts::AssumeRoleProvider;
use aws_config::web_identity_token::{self, StaticConfiguration};
use aws_credential_types::provider::error::CredentialsError;
use aws_sdk_sts::config::{Credentials, Region};
use aws_sdk_sts::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_async::future::pagination_stream::PaginationStream;
use aws_smithy_types_convert::stream::PaginationStreamExt;
use aws_types::SdkConfig;
use futures::{Stream, TryStreamExt};
use reqwest::StatusCode;

use crate::errors::ProviderError;
use crate::provider::{Operation, Progress, Provider};
use crate::resource::Location;
use crate::supplier::Scope;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws-pricing")]
mod pricing;

#[cfg(feature = "aws-pricing")]
pub use pricing::products;

// --- [VALUES] --------------------------------------------------------------------------

const SESSION: &str = "resource-operations";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    Key { id: &'credential str, secret: &'credential str, session_token: Option<&'credential str> },
    WebIdentity { role: &'credential str, token_file: &'credential Path },
    AssumeRole { role: &'credential str, external_id: Option<&'credential str> },
    Environment,
}

#[derive(Debug, Clone)]
pub struct Account {
    config: SdkConfig,
    location: Location,
}

impl Account {
    #[must_use]
    pub fn new(config: &SdkConfig, location: Location) -> Self { Self { config: within(config, &location), location } }

    #[must_use]
    pub const fn config(&self) -> &SdkConfig { &self.config }

    #[must_use]
    pub fn at(&self, location: &Location) -> SdkConfig { within(&self.config, location) }

    #[must_use]
    pub fn zone(&self, names: [Option<&str>; 2]) -> Option<String> {
        let selected = |name: &&str| self.location.zone.as_deref() == Some(*name);
        names.into_iter().flatten().find(selected).or(names[0]).or(names[1]).map(str::to_owned)
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { Provider::Aws }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { account_id(&self.config).await.map(Some) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { Err(Provider::Aws.refuse(operation, "AWS names no operation. Read the resource until it settles")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCOUNTS]

pub async fn connect(credential: Credential<'_>, region: Option<&str>) -> SdkConfig {
    let region = region.map(|region| Region::new(region.to_owned()));
    let loader = aws_config::defaults(BehaviorVersion::latest()).region(RegionProviderChain::first_try(region.clone()).or_default_provider());
    match credential {
        Credential::Key { id, secret, session_token } => loader.credentials_provider(Credentials::new(id, secret, session_token.map(str::to_owned), None, "configured")),
        Credential::WebIdentity { role, token_file } => {
            let identity = StaticConfiguration { web_identity_token_file: token_file.to_path_buf(), role_arn: role.to_owned(), session_name: SESSION.to_owned() };
            let provider = web_identity_token::Builder::default().configure(&ProviderConfig::default().with_region(region)).static_configuration(identity);
            loader.credentials_provider(provider.build())
        }
        Credential::AssumeRole { role, external_id } => {
            let provider = AssumeRoleProvider::builder(role).session_name(SESSION);
            let provider = match external_id {
                Some(id) => provider.external_id(id),
                None => provider,
            };
            let provider = match region {
                Some(region) => provider.region(region),
                None => provider,
            };
            loader.credentials_provider(provider.build().await)
        }
        Credential::Environment => loader,
    }
    .load()
    .await
}

fn within(config: &SdkConfig, location: &Location) -> SdkConfig {
    match &location.region {
        Some(region) => config.clone().into_builder().region(Region::new(region.clone())).build(),
        None => config.clone(),
    }
}

#[must_use]
pub fn home_region(region: &str) -> &'static str {
    [("cn-", "cn-northwest-1"), ("eusc-", "eusc-de-east-1"), ("us-gov-", "us-gov-west-1")].into_iter().find(|(partition, _)| region.starts_with(partition)).map_or("us-east-1", |(_, home)| home)
}

pub async fn account_id(config: &SdkConfig) -> Result<String, ProviderError> {
    let caller = aws_sdk_sts::Client::new(config).get_caller_identity().send().await.map_err(read_error("identify the AWS account"))?;
    caller.account.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::sdk(Provider::Aws, "identify the AWS account")("the caller identity omitted the account ID"))
}

// --- [ANSWERS]

pub fn items<T, E>(pages: PaginationStream<Result<T, SdkError<E>>>, operation: &'static str) -> impl Stream<Item = Result<T, ProviderError>>
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    pages.into_stream_03x().map_err(read_error(operation))
}

pub fn read_error<E>(operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let code = source.as_service_error().and_then(ProvideErrorMetadata::code);
        let status = match code {
            Some("AuthFailure" | "InvalidClientTokenId" | "UnrecognizedClientException" | "ExpiredToken" | "ExpiredTokenException") => Some(StatusCode::UNAUTHORIZED),
            Some("UnauthorizedOperation" | "AccessDenied" | "AccessDeniedException") => Some(StatusCode::FORBIDDEN),
            _ => source.raw_response().and_then(|response| StatusCode::from_u16(response.status().as_u16()).ok()),
        };
        ProviderError::Sdk { provider: Provider::Aws, operation, status, after: None, code: code.map(str::to_owned), source: Box::new(source) }
    }
}

pub fn write_error<E>(operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let rejected = matches!(source, SdkError::ConstructionFailure(_))
            || iter::successors(Some(&source as &(dyn error::Error + 'static)), |cause| cause.source()).any(<dyn error::Error>::is::<CredentialsError>)
            || matches!(
                source.as_service_error().and_then(ProvideErrorMetadata::code),
                Some("InsufficientInstanceCapacity" | "InstanceLimitExceeded" | "VcpuLimitExceeded" | "InsufficientFreeAddressesInSubnet")
            );
        let error = read_error(operation)(source);
        if rejected { error } else { error.mutation() }
    }
}
