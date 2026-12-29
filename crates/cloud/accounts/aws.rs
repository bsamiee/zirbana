use core::error;
use std::{path::Path, sync::Arc, sync::LazyLock};

use async_trait::async_trait;
use aws_config::sts::{AssumeRoleProvider, AssumeRoleProviderBuilder};
use aws_config::web_identity_token::{self, StaticConfiguration};
use aws_config::{BehaviorVersion, meta::region::RegionProviderChain, provider_config::ProviderConfig};
use aws_credential_types::Credentials;
use aws_credential_types::provider::{ProvideCredentials, error::CredentialsError, future};
use aws_sdk_route53::config::endpoint::{DefaultResolver, Params, ResolveEndpoint};
use aws_sdk_sts::config::{Region, SharedCredentialsProvider};
use aws_sdk_sts::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_async::future::pagination_stream::PaginationStream;
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::{client::orchestrator::HttpRequest, client::result::ConnectorError};
use aws_smithy_types_convert::stream::PaginationStreamExt;
use aws_types::{SdkConfig, sdk_config};
use futures::{FutureExt, Stream, TryStreamExt};
use reqwest::Url;
#[cfg(feature = "aws-secrets")]
use secrecy::SecretSlice;

use crate::aws_sdk::{self, AccessKey, role_status};
#[cfg(any(feature = "aws-dns", feature = "aws-secrets"))]
use crate::errors::present;
use crate::errors::{ProviderError, causes, is_unconnected};
use crate::http::{reachability, record_reachable, record_unreachable};
#[cfg(feature = "aws-dns")]
use crate::provider::{Operation, OperationReceipt, Progress};
use crate::supplier::{Cache, Scope};
use crate::{provider::Provider, resource::Location};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws-pricing")]
mod pricing;

// --- [VALUES] --------------------------------------------------------------------------

const SESSION: &str = "resource-operations";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    Key(AccessKey<'credential>),
    WebIdentity { role: &'credential str, token_file: &'credential Path },
    AssumeRole { role: &'credential str, external_id: Option<&'credential str> },
    Environment,
}

#[derive(Debug, Clone)]
pub struct Account {
    config: SdkConfig,
    location: Location,
    pub cache: Cache,
}

impl Account {
    #[must_use]
    pub fn new(config: &SdkConfig, location: Location) -> Self {
        let transport = config.http_client().unwrap_or_else(transport);
        let opened = Self { config: config.clone().into_builder().http_client(transport).build(), location, cache: Cache::default() };
        Self { config: opened.at(&opened.location), ..opened }
    }

    #[must_use]
    pub const fn config(&self) -> &SdkConfig { &self.config }

    #[must_use]
    pub fn at(&self, location: &Location) -> SdkConfig {
        let region = location.region.clone().map(Region::new).or_else(|| self.config.region().cloned());
        self.config.clone().into_builder().region(region).build()
    }

    #[must_use]
    pub fn in_zone(&self, zone: Option<&str>) -> Self { Self { location: Location { zone: zone.map(str::to_owned), ..self.location.clone() }, ..self.clone() } }

    pub async fn credentials(&self) -> Result<Credentials, ProviderError> { self.credentials_provider()?.provide_credentials().await.map_err(ProviderError::sdk(Provider::Aws, "issue credentials")) }

    pub(crate) fn credentials_provider(&self) -> Result<SharedCredentialsProvider, ProviderError> {
        self.config.credentials_provider().ok_or_else(|| Provider::Aws.refuse("the request", "its configuration has no source of credentials"))
    }

    #[must_use]
    pub fn zone(&self, names: [Option<&str>; 2]) -> Option<String> {
        let [primary, alternate] = names;
        alternate.filter(|name| self.location.zone.as_deref() == Some(*name)).or(primary).or(alternate).map(str::to_owned)
    }
}

#[async_trait]
impl Scope for Account {
    fn provider(&self) -> Provider { Provider::Aws }

    fn location(&self) -> &Location { &self.location }

    fn region(&self) -> Result<&str, ProviderError> { self.config.region().map(AsRef::as_ref).ok_or_else(|| Provider::Aws.refuse("the request", "it needs a region")) }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.cache.get("account", async || account_id(&self.config).await).await.map(Some) }

    #[cfg(feature = "aws-dns")]
    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        const READ: &str = "read the Route 53 change";
        let change = receipt.decode::<String>(Provider::Aws)?;
        let answer = present(aws_sdk_route53::Client::new(&self.config).get_change().id(&change).send().await.map_err(read_error(READ)))?;
        match answer.map(|answer| answer.change_info.map(|info| info.status)) {
            None => Ok(Progress::Expired),
            Some(Some(aws_sdk_route53::types::ChangeStatus::Insync)) => Ok(Progress::Finished),
            Some(Some(aws_sdk_route53::types::ChangeStatus::Pending)) => Ok(Progress::Pending { after: None }),
            Some(status) => Err(ProviderError::sdk(Provider::Aws, READ)(format!("{change} reported {status:?}"))),
        }
    }
}

#[derive(Debug)]
struct DefaultCredentials(SharedCredentialsProvider);

impl DefaultCredentials {
    fn missing_login(failure: &CredentialsError) -> Option<fn(ProviderError) -> CredentialsError> {
        let is_role_refused = causes(failure).any(|cause| role_status(cause).is_some());
        causes(failure).filter(|_| !is_role_refused).find_map(|cause| {
            let kind: fn(ProviderError) -> CredentialsError = match cause.downcast_ref::<CredentialsError>()? {
                CredentialsError::CredentialsNotLoaded(_) => CredentialsError::not_loaded,
                CredentialsError::NonRecoverable(_) => CredentialsError::non_recoverable,
                CredentialsError::SourceExpired(_) => CredentialsError::source_expired,
                _ => return None,
            };
            Some(kind)
        })
    }
}

impl ProvideCredentials for DefaultCredentials {
    fn provide_credentials<'provider>(&'provider self) -> future::ProvideCredentials<'provider>
    where Self: 'provider {
        future::ProvideCredentials::new(async {
            self.0.provide_credentials().await.map_err(|failure| {
                let remedy = "Run `aws login` or `aws sso login`, or set `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`";
                let kind = Self::missing_login(&failure);
                match kind {
                    Some(kind) => kind(ProviderError::SignedOut { provider: Provider::Aws, remedy, source: Arc::new(failure) }),
                    None => failure,
                }
            })
        })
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

pub async fn connect(credential: Credential<'_>, region: Option<&str>) -> SdkConfig {
    let region = RegionProviderChain::first_try(region.map(|region| Region::new(region.to_owned()))).or_default_provider();
    let config = aws_config::defaults(BehaviorVersion::latest()).region(region).http_client(transport()).load().await;
    let chain = config.credentials_provider().map(|chain| SharedCredentialsProvider::new(DefaultCredentials(chain)));
    let config = chain.into_iter().fold(config.into_builder(), sdk_config::Builder::credentials_provider).build();
    let credentials = match credential {
        Credential::Environment => return config,
        Credential::Key(key) => SharedCredentialsProvider::new(key.credentials()),
        Credential::WebIdentity { role, token_file } => {
            let identity = StaticConfiguration { web_identity_token_file: token_file.to_path_buf(), role_arn: role.to_owned(), session_name: SESSION.to_owned() };
            let settings = ProviderConfig::default().with_region(config.region().cloned()).with_http_client(transport());
            SharedCredentialsProvider::new(web_identity_token::Builder::default().configure(&settings).static_configuration(identity).build())
        }
        Credential::AssumeRole { role, external_id } => {
            let provider = AssumeRoleProvider::builder(role).session_name(SESSION).configure(&config);
            let provider = external_id.into_iter().fold(provider, AssumeRoleProviderBuilder::external_id);
            SharedCredentialsProvider::new(provider.build().await)
        }
    };
    config.into_builder().credentials_provider(credentials).build()
}

fn transport() -> SharedHttpClient {
    let shared = aws_sdk::http_client();
    http_client_fn(move |settings, components| SharedHttpConnector::new(ReachabilityConnector(shared.http_connector(settings, components))))
}

fn is_last_attempt(request: &str) -> bool {
    let count = |name: &str| request.split("; ").filter_map(|pair| pair.split_once('=')).find(|(stated, _)| *stated == name)?.1.parse::<u32>().ok();
    count("attempt").zip(count("max")).is_some_and(|(attempt, max)| attempt >= max)
}

#[must_use]
pub fn home_region(region: &str) -> String {
    static RESOLVER: LazyLock<DefaultResolver> = LazyLock::new(DefaultResolver::new);
    let supplied = match region {
        "" => "us-east-1",
        name => name,
    };
    let params = Params::builder().region(supplied).build().ok();
    let endpoint = params.and_then(|params| ResolveEndpoint::resolve_endpoint(&*RESOLVER, &params).now_or_never()?.ok());
    let home = endpoint.as_ref().and_then(|endpoint| endpoint.auth_schemes().iter().find_map(|scheme| scheme.get("signingRegion")?.as_string()));
    home.unwrap_or(supplied).to_owned()
}

pub async fn account_id(config: &SdkConfig) -> Result<String, ProviderError> {
    let caller = aws_sdk_sts::Client::new(config).get_caller_identity().send().await.map_err(read_error("identify the AWS account"))?;
    caller.account.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::sdk(Provider::Aws, "identify the AWS account")("the caller identity omitted the account ID"))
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

#[cfg(feature = "aws-pricing")]
pub use pricing::products;
