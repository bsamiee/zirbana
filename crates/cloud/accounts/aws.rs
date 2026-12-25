use core::error;
use std::path::Path;
use std::sync::OnceLock;

use async_trait::async_trait;
use aws_config::BehaviorVersion;
use aws_config::meta::region::RegionProviderChain;
use aws_config::provider_config::ProviderConfig;
use aws_config::sts::AssumeRoleProvider;
use aws_config::web_identity_token::{self, StaticConfiguration};
use aws_sdk_sts::config::{Credentials, Region, SharedCredentialsProvider};
use aws_sdk_sts::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_async::future::pagination_stream::PaginationStream;
use aws_smithy_http_client::proxy::ProxyConfig;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_smithy_http_client::{Connector, tls};
use aws_smithy_runtime_api::client::http::{HttpConnectorSettings, SharedHttpClient};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types_convert::stream::PaginationStreamExt;
use aws_types::SdkConfig;
use futures::{Stream, TryStreamExt};

use crate::aws_sdk;
use crate::cache::Cache;
use crate::errors::ProviderError;
use crate::provider::Provider;
#[cfg(feature = "aws-dns")]
use crate::provider::{Operation, Progress};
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
    cache: Cache,
}

impl Account {
    #[must_use]
    pub fn new(config: &SdkConfig, location: Location) -> Self {
        let transport = config.http_client().unwrap_or_else(pooled);
        Self { config: within(config, &location).into_builder().http_client(transport).build(), location, cache: Cache::default() }
    }

    #[must_use]
    pub const fn config(&self) -> &SdkConfig { &self.config }

    #[must_use]
    pub fn at(&self, location: &Location) -> SdkConfig { within(&self.config, location) }

    #[must_use]
    pub fn zone(&self, names: [Option<&str>; 2]) -> Option<String> {
        let selected = |name: &&str| self.location.zone.as_deref() == Some(*name);
        names.into_iter().flatten().find(selected).or(names[0]).or(names[1]).map(str::to_owned)
    }

    pub async fn cached<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        self.cache.get(Provider::Aws, key, load).await
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { Provider::Aws }

    fn location(&self) -> &Location { &self.location }

    fn region(&self) -> Result<&str, ProviderError> {
        self.config.region().map(AsRef::as_ref).ok_or_else(|| Provider::Aws.refuse("the request", "it needs a region"))
    }

    async fn account(&self) -> Result<Option<String>, ProviderError> { account_id(&self.config).await.map(Some) }

    #[cfg(feature = "aws-dns")]
    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { crate::route53::progress(&self.config, &operation.receipt::<String>(Provider::Aws)?).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCOUNTS]

pub async fn connect(credential: Credential<'_>, region: Option<&str>) -> SdkConfig {
    let region = RegionProviderChain::first_try(region.map(|region| Region::new(region.to_owned()))).or_default_provider();
    let config = aws_config::defaults(BehaviorVersion::latest()).region(region).load().await;
    let credentials = match credential {
        Credential::Key { id, secret, session_token } => Some(SharedCredentialsProvider::new(Credentials::new(id, secret, session_token.map(str::to_owned), None, "configured"))),
        Credential::WebIdentity { role, token_file } => {
            let identity = StaticConfiguration { web_identity_token_file: token_file.to_path_buf(), role_arn: role.to_owned(), session_name: SESSION.to_owned() };
            let settings = ProviderConfig::default().with_region(config.region().cloned());
            Some(SharedCredentialsProvider::new(web_identity_token::Builder::default().configure(&settings).static_configuration(identity).build()))
        }
        Credential::AssumeRole { role, external_id } => {
            let provider = AssumeRoleProvider::builder(role).session_name(SESSION).configure(&config);
            let provider = match external_id {
                Some(id) => provider.external_id(id),
                None => provider,
            };
            Some(SharedCredentialsProvider::new(provider.build().await))
        }
        Credential::Environment => config.credentials_provider(),
    };
    let mut connected = config.into_builder();
    connected.set_credentials_provider(credentials);
    connected.build()
}

fn pooled() -> SharedHttpClient {
    static CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    let connector = |settings: Option<&HttpConnectorSettings>, components: Option<&RuntimeComponents>| {
        let mut builder = Connector::builder().proxy_config(ProxyConfig::from_env()).tls_provider(tls::Provider::Rustls(CryptoMode::AwsLc));
        builder.set_connector_settings(settings.cloned()).set_sleep_impl(components.and_then(RuntimeComponents::sleep_impl));
        builder.build()
    };
    CLIENT.get_or_init(|| aws_smithy_http_client::Builder::new().build_with_connector_fn(connector)).clone()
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
    aws_sdk::read_error(Provider::Aws, operation)
}

pub fn write_error<E>(operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    aws_sdk::write_error(Provider::Aws, operation)
}
