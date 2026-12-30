use core::error;

use async_trait::async_trait;
use aws_credential_types::{Credentials, provider::ProvideCredentials};
use aws_sdk_sts::config::{Region, SharedCredentialsProvider};
use aws_sdk_sts::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_async::future::pagination_stream::PaginationStream;
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::{client::orchestrator::HttpRequest, client::result::ConnectorError};
use aws_smithy_types_convert::stream::PaginationStreamExt;
use aws_types::{SdkConfig, sdk_config};
use futures::{Stream, TryStreamExt};
use reqwest::Url;
#[cfg(feature = "aws-secrets")]
use secrecy::SecretSlice;

use crate::aws_sdk;
#[cfg(any(feature = "aws-dns", feature = "aws-secrets"))]
use crate::errors::present;
use crate::errors::{ProviderError, causes, is_unconnected};
use crate::http::{Cache, reachability, record_reachable, record_unreachable};
#[cfg(feature = "aws-dns")]
use crate::operations::{Operation, OperationReceipt, Progress};
use crate::supplier::Scope;
use crate::{provider::Provider, resource::Location};

// --- [MODULES] -------------------------------------------------------------------------

mod credentials;
#[cfg(feature = "aws-compute")]
pub mod ec2;
mod partitions;
#[cfg(feature = "aws-pricing")]
mod pricing;
#[cfg(feature = "aws-quotas")]
mod quotas;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Account {
    config: SdkConfig,
    location: Location,
    pub cache: Cache,
}

impl Account {
    #[must_use]
    pub fn new(config: &SdkConfig, location: Location) -> Self {
        let config = regional(config, &location).http_client(config.http_client().unwrap_or_else(transport)).build();
        Self { config, location, cache: Cache::default() }
    }

    #[must_use]
    pub const fn config(&self) -> &SdkConfig { &self.config }

    #[must_use]
    pub fn at(&self, location: &Location) -> SdkConfig { regional(&self.config, location).build() }

    #[must_use]
    pub fn in_zone(&self, zone: Option<&str>) -> Self { Self { location: Location { zone: zone.map(str::to_owned), ..self.location.clone() }, ..self.clone() } }

    pub async fn credentials(&self) -> Result<Credentials, ProviderError> { self.credentials_provider()?.provide_credentials().await.map_err(ProviderError::sdk(Provider::Aws, "issue credentials")) }

    pub(crate) fn credentials_provider(&self) -> Result<SharedCredentialsProvider, ProviderError> {
        self.config.credentials_provider().ok_or_else(|| Provider::Aws.refuse("the request", "its configuration has no source of credentials"))
    }

    pub async fn account_id(&self) -> Result<String, ProviderError> {
        const IDENTIFY: &str = "identify the AWS account";
        let identify = async || {
            let caller = aws_sdk_sts::Client::new(&self.config).get_caller_identity().send().await.map_err(read_error(IDENTIFY))?;
            caller.account.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::sdk(Provider::Aws, IDENTIFY)("the caller identity omitted the account ID"))
        };
        self.cache.get("account", identify).await
    }

    #[must_use]
    pub fn zone(&self, AvailabilityZone { id, name }: AvailabilityZone<&str>) -> Option<String> { name.filter(|name| self.location.zone.as_deref() == Some(*name)).or(id).or(name).map(str::to_owned) }

    #[must_use]
    pub fn zone_reference(&self, zone: Option<&str>) -> AvailabilityZone<String> {
        let region = self.config.region().map(AsRef::<str>::as_ref);
        let is_name = |zone: &str| region.is_some_and(|region| zone.starts_with(region));
        match zone.map(str::to_owned) {
            Some(name) if is_name(&name) => AvailabilityZone { id: None, name: Some(name) },
            id => AvailabilityZone { id, name: None },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvailabilityZone<Text> {
    pub id: Option<Text>,
    pub name: Option<Text>,
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { Provider::Aws }

    fn location(&self) -> &Location { &self.location }

    fn region(&self) -> Result<&str, ProviderError> { self.config.region().map(AsRef::as_ref).ok_or_else(|| Provider::Aws.refuse("the request", "it needs a region")) }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.account_id().await.map(Some) }

    #[cfg(feature = "aws-dns")]
    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        let change = receipt.decode::<String>(Provider::Aws)?;
        let answer = present(aws_sdk_route53::Client::new(&self.config).get_change().id(&change).send().await.map_err(read_error("read the Route 53 change")))?;
        match answer.map(|answer| answer.change_info.map(|info| info.status)) {
            None => Ok(Progress::Expired),
            Some(Some(aws_sdk_route53::types::ChangeStatus::Insync)) => Ok(Progress::Finished),
            Some(Some(aws_sdk_route53::types::ChangeStatus::Pending)) => Ok(Progress::Pending { after: None }),
            Some(Some(status)) => Ok(Progress::unrecognized(Provider::Aws, &change, status)),
            Some(None) => Err(ProviderError::incomplete(Provider::Aws, &change)),
        }
    }
}

#[derive(Debug, Clone)]
struct ReachabilityConnector(SharedHttpConnector);

impl HttpConnector for ReachabilityConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let host = Url::parse(request.uri()).map_or_default(|url| url.authority().to_owned());
        let given = |failure: ProviderError| ConnectorError::other(failure.into(), None);
        if let Some(Err(earlier)) = reachability(&host) {
            return HttpConnectorFuture::ready(Err(given(earlier)));
        }
        let is_last = request.headers().get("amz-sdk-request").is_some_and(is_last_attempt);
        let answering = self.0.call(request);
        HttpConnectorFuture::new(async move {
            match answering.await {
                Err(failure) if is_last && !matches!(reachability(&host), Some(Ok(()))) && causes(&failure).any(is_unconnected) =>
                    Err(given(record_unreachable(Provider::Aws, &host, ProviderError::sdk(Provider::Aws, "connect")(failure)))),
                answer => answer.inspect(|_| record_reachable(&host)),
            }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCOUNTS]

#[cfg(feature = "aws-secrets")]
pub async fn secret(config: &SdkConfig, name: &str, stage: Option<&str>) -> Result<Option<crate::SecretVersion<SecretSlice<u8>>>, ProviderError> {
    let request = aws_sdk_secretsmanager::Client::new(config).get_secret_value().secret_id(name).set_version_stage(stage.map(str::to_owned));
    present(request.send().await.map_err(read_error("read a Secrets Manager secret")))?
        .map(|value| {
            value
                .secret_string
                .map(String::into_bytes)
                .or_else(|| value.secret_binary.map(aws_smithy_types::Blob::into_inner))
                .map(|bytes| crate::SecretVersion { value: SecretSlice::from(bytes), version: value.version_id })
                .ok_or_else(|| ProviderError::Unusable { provider: Provider::Aws, defect: "no secret value", resource: name.to_owned() })
        })
        .transpose()
}

fn transport() -> SharedHttpClient {
    let shared = aws_sdk::http_client();
    http_client_fn(move |settings, components| SharedHttpConnector::new(ReachabilityConnector(shared.http_connector(settings, components))))
}

fn is_last_attempt(request: &str) -> bool {
    let count = |name: &str| request.split("; ").filter_map(|pair| pair.split_once('=')).find(|(stated, _)| *stated == name)?.1.parse::<u32>().ok();
    count("attempt").zip(count("max")).is_some_and(|(attempt, max)| attempt >= max)
}

fn regional(config: &SdkConfig, location: &Location) -> sdk_config::Builder {
    let region = location.region.clone().map(Region::new).or_else(|| config.region().cloned());
    config.to_builder().region(region)
}

// --- [ANSWERS]

#[cfg(feature = "aws-dns")]
#[must_use]
pub fn submitted(change: &aws_sdk_route53::types::ChangeInfo) -> Operation { Operation::new(Provider::Aws, change.id().into()) }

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

// --- [EXPORTS] -------------------------------------------------------------------------

pub use credentials::{Credential, connect};
pub use partitions::{home_region, regional_domain};
#[cfg(feature = "aws-pricing")]
pub use pricing::products;
