use core::error;
use std::env;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use azure_core::cloud::CloudConfiguration;
use azure_core::cloud::resource_manager::CloudConfigurationExt;
use azure_core::credentials::{AccessToken, Secret, TokenCredential, TokenRequestOptions};
use azure_core::error::ErrorKind;
use azure_core::http::headers::{ETAG, HeaderName, IF_MATCH};
use azure_core::http::policies::Policy;
use azure_core::http::policies::auth::BearerTokenAuthorizationPolicy;
use azure_core::http::request::options::ClientRequestId;
use azure_core::http::{ClientOptions, Context, Method, Pipeline, RawResponse, Request, RetryOptions, StatusCode, Transport, Url};
use azure_core::time::{Duration, OffsetDateTime};
use azure_identity::{
    ClientAssertionCredentialOptions, ClientSecretCredential, ClientSecretCredentialOptions, DeveloperToolsCredential, ManagedIdentityCredential, ManagedIdentityCredentialOptions,
    WorkloadIdentityCredential, WorkloadIdentityCredentialOptions,
};
use futures::{Stream, TryStreamExt, stream};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::cache::Cache;
use crate::errors::{Answer, ProviderError};
use crate::http::{continuation, pages, parse, retry_after};
use crate::provider::{Operation, Provider};

// --- [MODULES] -------------------------------------------------------------------------

mod operations;
mod resources;
mod subscription;

pub use operations::is_pending;
pub use resources::{COMPUTE_API, DISK_API, InterfaceAddress, NETWORK_API, NetworkInterface, Page, Reference, Resource, ResourceId, Revision, Sku, identified_url, resource_url};
pub use subscription::{ResourceType, Subscription};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const ENDPOINT: &str = "https://management.azure.com/";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(&'credential str),
    ClientSecret { tenant: &'credential str, client: &'credential str, secret: &'credential str },
    WorkloadIdentity { tenant: &'credential str, client: &'credential str, token_file: &'credential Path },
    Environment,
}

#[derive(Debug, Clone)]
pub struct Client(Arc<Connection>);

#[derive(Debug)]
struct Connection {
    queries: Pipeline,
    mutations: Pipeline,
    endpoint: Url,
    cache: Cache,
}

impl Client {
    pub fn connect(credential: Credential<'_>, authority_host: Option<&str>) -> Result<Self, ProviderError> {
        let cloud = cloud(authority_host.map_or_else(|| env::var("AZURE_AUTHORITY_HOST").unwrap_or_default(), str::to_owned).as_str())?;
        let endpoint = Url::parse(cloud.endpoint().unwrap_or(ENDPOINT)).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
        let scope = cloud.default_scope().map_err(ProviderError::sdk(PROVIDER, "select the token scope"))?;
        let client_options = ClientOptions { cloud: Some(Arc::new(cloud)), ..ClientOptions::default() };
        let provider: Arc<dyn TokenCredential> = match credential {
            Credential::AccessToken(token) => Arc::new(IssuedToken(Secret::new(token.to_owned()))),
            Credential::ClientSecret { tenant, client, secret } => {
                let options = ClientSecretCredentialOptions { client_options };
                ClientSecretCredential::new(tenant, client.to_owned(), Secret::new(secret.to_owned()), Some(options)).map_err(ProviderError::sdk(PROVIDER, "build client credential"))?
            }
            Credential::WorkloadIdentity { tenant, client, token_file } => workload_identity(client_options, Some((tenant, client, token_file)))?,
            Credential::Environment => environment(client_options)?,
        };
        let authorization: Arc<dyn Policy> = Arc::new(BearerTokenAuthorizationPolicy::new(provider, [scope]));
        let transport = Transport::new(Arc::new(crate::http::client()?));
        let pipeline = |retry| Pipeline::new(None, None, ClientOptions { transport: Some(transport.clone()), retry, ..ClientOptions::default() }, Vec::new(), vec![Arc::clone(&authorization)], None);
        Ok(Self(Arc::new(Connection { queries: pipeline(RetryOptions::default()), mutations: pipeline(RetryOptions::none()), endpoint, cache: Cache::default() })))
    }

    async fn exchange(&self, pipeline: &Pipeline, mut request: Request, context: &Context<'_>) -> azure_core::Result<RawResponse> {
        let operation = format!("{} {}", request.method(), request.url());
        pipeline.send(context, &mut request, None).await.map_err(|error| error.with_context_fn(|| operation))
    }

    pub fn resolve_url(&self, mut url: Url) -> Result<Url, ProviderError> {
        let is_at = |address: &Url, endpoint: &Url| address.origin() == endpoint.origin() && address.username().is_empty() && address.password().is_none();
        let public = Url::parse(ENDPOINT).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
        url.set_fragment(None);
        match () {
            () if is_at(&url, &self.0.endpoint) => Ok(url),
            () if is_at(&url, &public) => {
                url.set_host(self.0.endpoint.host_str()).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
                Ok(url)
            }
            () => Err(PROVIDER.refuse(url, "the URL is outside the Resource Manager endpoint")),
        }
    }

    // --- [QUERIES]

    pub async fn send(&self, mut request: Request) -> Result<RawResponse, ProviderError> {
        *request.url_mut() = self.resolve_url(request.url().clone())?;
        self.exchange(&self.0.queries, request, &Context::default()).await.map_err(ProviderError::sdk(PROVIDER, "read the Azure resource"))
    }

    pub async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, ProviderError> { decode(&self.send(Request::new(url, Method::Get)).await?) }

    pub async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>, ProviderError> { self.read(url).await?.map(|response| decode(&response)).transpose() }

    pub async fn resource<P: DeserializeOwned>(&self, url: &Url) -> Result<Option<Resource<P>>, ProviderError> {
        let versioned = |response: RawResponse| {
            let found: Resource<P> = decode(&response)?;
            let etag = found.etag.or_else(|| response.headers().get_optional_str(&ETAG).map(str::to_owned));
            Ok(Resource { etag, ..found })
        };
        self.read(url).await?.map(versioned).transpose()
    }

    async fn read(&self, url: &Url) -> Result<Option<RawResponse>, ProviderError> {
        match self.send(Request::new(url.clone(), Method::Get)).await {
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(None),
            response => response.map(Some),
        }
    }

    pub fn list<T: DeserializeOwned + Send + 'static>(&self, first: Url, next: fn(&mut T) -> Option<String>) -> impl Stream<Item = Result<T, ProviderError>> {
        stream::iter([self.resolve_url(first)]).map_ok(move |first| pages(PROVIDER, first, move |url| self.read_page(url, next))).try_flatten()
    }

    async fn read_page<T: DeserializeOwned>(&self, url: Url, next: fn(&mut T) -> Option<String>) -> Result<(T, Result<Option<Url>, ProviderError>), ProviderError> {
        let address = url.clone();
        let mut page = self.get(url).await?;
        let next = next(&mut page).map(|link| continuation(PROVIDER, &address, &link, str::eq_ignore_ascii_case)).transpose().map(Option::flatten);
        Ok((page, next))
    }

    pub async fn cached<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        self.0.cache.get(PROVIDER, key, load).await
    }

    // --- [CHANGES]

    pub async fn change(
        &self,
        operation: &'static str,
        method: Method,
        url: &Url,
        revision: Option<Revision<'_>>,
        attempt: Uuid,
        body: Option<&impl Serialize>,
    ) -> Result<Option<Operation>, ProviderError> {
        let url = self.resolve_url(url.clone())?;
        let mut request = Request::new(url.clone(), method);
        match revision {
            Some(Revision::New) => request.insert_header(HeaderName::from_static("if-none-match"), "*"),
            Some(Revision::Match(etag)) => request.insert_header(IF_MATCH, etag.to_owned()),
            None => {}
        }
        body.map(|body| request.set_json(body)).transpose().map_err(ProviderError::sdk(PROVIDER, "encode the resource change"))?;
        let context = Context::new().with_value(ClientRequestId::new(attempt.to_string()));
        match self.exchange(&self.0.mutations, request, &context).await {
            Err(error) if method == Method::Delete && error.http_status() == Some(StatusCode::NotFound) => Ok(None),
            Err(error) => Err(ProviderError::sdk(PROVIDER, operation)(error).mutation()),
            Ok(response) => operations::started(method, &url, &response).map_err(ProviderError::unconfirmed),
        }
    }

    pub async fn tag(&self, resource: &Url, operation: &'static str, tags: &impl Serialize, attempt: Uuid) -> Result<(), ProviderError> {
        let mut url = resource.clone();
        url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, resource))?.extend(["providers", "Microsoft.Resources", "tags", "default"]);
        url.query_pairs_mut().clear().append_pair("api-version", "2021-04-01");
        let body = serde_json::json!({ "operation": operation, "properties": { "tags": tags } });
        self.change("tag the Azure resource", Method::Patch, &url, None, attempt, Some(&body)).await.map(drop)
    }
}

#[derive(Debug)]
struct IssuedToken(Secret);

#[async_trait]
impl TokenCredential for IssuedToken {
    async fn get_token(&self, _: &[&str], _: Option<TokenRequestOptions<'_>>) -> azure_core::Result<AccessToken> { Ok(AccessToken::new(self.0.clone(), OffsetDateTime::now_utc() + Duration::HOUR)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode<T: DeserializeOwned>(response: &RawResponse) -> Result<T, ProviderError> { parse(response.body().as_ref()).map_err(ProviderError::sdk(PROVIDER, "decode the Azure resource")) }

fn environment(client_options: ClientOptions) -> Result<Arc<dyn TokenCredential>, ProviderError> {
    Ok(match () {
        () if env::var_os("AZURE_FEDERATED_TOKEN_FILE").is_some() => workload_identity(client_options, None)?,
        () if ["IDENTITY_ENDPOINT", "MSI_ENDPOINT"].into_iter().any(|name| env::var_os(name).is_some())
            || env::var("AZURE_TOKEN_CREDENTIALS").is_ok_and(|value| value.eq_ignore_ascii_case("ManagedIdentityCredential")) =>
            ManagedIdentityCredential::new(Some(ManagedIdentityCredentialOptions { client_options, ..ManagedIdentityCredentialOptions::default() }))
                .map_err(ProviderError::sdk(PROVIDER, "use managed identity"))?,
        () => DeveloperToolsCredential::new(None).map_err(ProviderError::sdk(PROVIDER, "use Azure developer credentials"))?,
    })
}

fn workload_identity(client_options: ClientOptions, settings: Option<(&str, &str, &Path)>) -> Result<Arc<dyn TokenCredential>, ProviderError> {
    let (tenant_id, client_id, token_file_path) = settings.map_or_default(|(tenant, client, path)| (Some(tenant.to_owned()), Some(client.to_owned()), Some(path.to_path_buf())));
    let options = WorkloadIdentityCredentialOptions { credential_options: ClientAssertionCredentialOptions { client_options }, tenant_id, client_id, token_file_path, ..Default::default() };
    Ok(WorkloadIdentityCredential::new(Some(options)).map_err(ProviderError::sdk(PROVIDER, "use workload identity"))?)
}

fn cloud(authority: &str) -> Result<CloudConfiguration, ProviderError> {
    match authority.trim_start_matches("https://").trim_end_matches('/') {
        "" | "login.microsoftonline.com" => Ok(CloudConfiguration::AzurePublic),
        "login.microsoftonline.us" => Ok(CloudConfiguration::AzureGovernment),
        "login.chinacloudapi.cn" | "login.partner.microsoftonline.cn" => Ok(CloudConfiguration::AzureChina),
        host => Err(PROVIDER.refuse(host, "it names no known Azure authority host")),
    }
}

pub(crate) fn answer(source: &(dyn error::Error + 'static)) -> Option<Answer> {
    let failure = source.downcast_ref::<azure_core::Error>()?;
    let (code, after) = match failure.kind() {
        ErrorKind::HttpResponse { error_code, raw_response, .. } =>
            (error_code.clone(), raw_response.as_ref().and_then(|response| retry_after(|name| response.headers().get_optional_str(&HeaderName::from_static(name))))),
        _ => (None, None),
    };
    let status = failure.http_status().map(u16::from).and_then(|status| reqwest::StatusCode::from_u16(status).ok());
    Some(Answer { status, after, code, unsent: matches!(failure.kind(), ErrorKind::Connection | ErrorKind::Credential) })
}
