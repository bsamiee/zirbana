use core::error;
use std::sync::LazyLock;

use async_trait::async_trait;
use aws_sdk_sts::config::{Region, endpoint::EndpointFuture};
use aws_sdk_sts::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_async::future::pagination_stream::PaginationStream;
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::{client::orchestrator::HttpRequest, client::result::ConnectorError};
use aws_smithy_types::endpoint::Endpoint;
use aws_smithy_types_convert::stream::PaginationStreamExt;
use aws_types::{SdkConfig, sdk_config};
use futures::{FutureExt, Stream, TryStreamExt};
use reqwest::Url;
#[cfg(feature = "aws-secrets")]
use secrecy::SecretSlice;

use crate::aws_sdk;
use crate::errors::{ProviderError, Refusal, causes, is_unconnected, present};
use crate::http::{Cache, reachability, record_reachable, record_unreachable};
use crate::operations::{Operation, Progress};
use crate::provider::{Login, Provider};
use crate::{resource::Location, supplier::Scope};

// --- [MODULES] -------------------------------------------------------------------------

mod credentials;
#[cfg(feature = "aws-compute")]
pub mod ec2;
#[cfg(feature = "aws-quotas")]
mod quotas;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Account {
    config: SdkConfig,
    location: Location,
    pub login: Result<Login, Refusal>,
    pub cache: Cache,
}

impl Account {
    pub fn new(config: &SdkConfig, location: Location) -> Self {
        let config = regional(config, &location).http_client(config.http_client().unwrap_or_else(transport)).build();
        Self { config, location, login: Ok(Login::Machine), cache: Cache::default() }
    }

    pub async fn connect(credential: Credential<'_>, region: Option<&str>) -> Self {
        let login = match credential {
            Credential::Key(key) => key.login(),
            Credential::Environment => Ok(Login::Machine),
            Credential::WebIdentity { .. } | Credential::AssumeRole { .. } => Err(Refusal::Unsupported("its login takes on a role. Supply an access key, or give the role to the machine")),
        };
        Self { login, ..Self::new(&connect(credential, region).await, Location { region: region.map(str::to_owned), zone: None }) }
    }

    pub const fn config(&self) -> &SdkConfig { &self.config }

    pub fn at(&self, location: &Location) -> SdkConfig { regional(&self.config, location).build() }

    pub fn in_zone(&self, zone: Option<&str>) -> Self { Self { location: Location { zone: zone.map(str::to_owned), ..self.location.clone() }, ..self.clone() } }

    pub async fn account_id(&self) -> Result<String, ProviderError> {
        let identify = async || {
            let caller = aws_sdk_sts::Client::new(&self.config).get_caller_identity().send().await.map_err(read_error)?;
            caller.account.filter(|id| !id.is_empty()).ok_or_else(|| ProviderError::incomplete(Provider::Aws, "the caller identity"))
        };
        self.cache.get("account", identify).await
    }

    pub fn zone(&self, AvailabilityZone { id, name }: AvailabilityZone<&str>) -> Option<String> { name.filter(|name| self.location.zone.as_deref() == Some(*name)).or(id).or(name).map(str::to_owned) }

    pub fn zone_reference(&self, zone: Option<&str>) -> AvailabilityZone<String> {
        let region = self.config.region().map(AsRef::<str>::as_ref);
        let is_name = |zone: &str| region.is_some_and(|region| zone.starts_with(region));
        match zone.map(str::to_owned) {
            Some(name) if is_name(&name) => AvailabilityZone { id: None, name: Some(name) },
            id => AvailabilityZone { id, name: None },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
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

    async fn progress(&self, receipt: &serde_json::Value) -> Result<Progress, ProviderError> {
        let change = Provider::Aws.decode::<String>(receipt)?;
        let answer = present(aws_sdk_route53::Client::new(&self.config).get_change().id(&change).send().await.map_err(read_error))?;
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
    let found = present(request.send().await.map_err(read_error))?.map(|found| {
        let value = found.secret_string.map(String::into_bytes).or_else(|| found.secret_binary.map(aws_smithy_types::Blob::into_inner));
        crate::SecretVersion::of(Provider::Aws, name, value.map(SecretSlice::from), found.version_id)
    });
    found.transpose()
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

// --- [PARTITIONS]

pub fn home_region(region: &str) -> String {
    static RESOLVER: LazyLock<aws_sdk_route53::config::endpoint::DefaultResolver> = LazyLock::new(aws_sdk_route53::config::endpoint::DefaultResolver::new);
    let supplied = match region {
        "" => "us-east-1",
        name => name,
    };
    let params = aws_sdk_route53::config::endpoint::Params::builder().region(supplied).build().ok();
    let endpoint = params.and_then(|params| resolved(aws_sdk_route53::config::endpoint::ResolveEndpoint::resolve_endpoint(&*RESOLVER, &params)));
    let home = endpoint.as_ref().and_then(|endpoint| endpoint.auth_schemes().iter().find_map(|scheme| scheme.get("signingRegion")?.as_string()));
    home.unwrap_or(supplied).to_owned()
}

pub fn regional_domain(region: &str) -> Result<String, ProviderError> {
    static RESOLVER: LazyLock<aws_sdk_sts::config::endpoint::DefaultResolver> = LazyLock::new(aws_sdk_sts::config::endpoint::DefaultResolver::new);
    let params = aws_sdk_sts::config::endpoint::Params::builder().region(region).build().ok();
    let endpoint = params.and_then(|params| resolved(aws_sdk_sts::config::endpoint::ResolveEndpoint::resolve_endpoint(&*RESOLVER, &params)));
    let domain = endpoint.as_ref().and_then(|endpoint| endpoint.url().strip_prefix("https://sts."));
    domain.map(str::to_owned).ok_or_else(|| Provider::Aws.refuse(region, "it names no AWS region"))
}

fn resolved(endpoint: EndpointFuture<'_>) -> Option<Endpoint> { endpoint.now_or_never()?.ok() }

// --- [ANSWERS]

pub fn submitted(change: &aws_sdk_route53::types::ChangeInfo) -> Operation { Operation::new(change.id()) }

pub fn items<T, E>(pages: PaginationStream<Result<T, SdkError<E>>>) -> impl Stream<Item = Result<T, ProviderError>>
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    pages.into_stream_03x().map_err(read_error)
}

pub fn read_error<E>(source: SdkError<E>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    aws_sdk::read_error(Provider::Aws)(source)
}

pub fn write_error<E>(source: SdkError<E>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    aws_sdk::write_error(Provider::Aws)(source)
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use credentials::answer;
pub use credentials::{Credential, connect};
#[cfg(feature = "aws-quotas")]
pub use quotas::ServiceQuotas;
