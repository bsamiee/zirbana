use core::error;
use std::env;
use std::sync::Arc;

use azure_core::cloud::CloudConfiguration;
use azure_core::cloud::resource_manager::CloudConfigurationExt;
use azure_core::credentials::{Secret, TokenCredential};
use azure_core::error::ErrorKind;
use azure_core::http::headers::{AUTHORIZATION, ETAG, HeaderName, IF_MATCH};
use azure_core::http::policies::Policy;
use azure_core::http::policies::auth::BearerTokenAuthorizationPolicy;
use azure_core::http::request::options::ClientRequestId;
use azure_core::http::{ClientOptions, Context, Method, Pipeline, RawResponse, Request, RetryOptions, StatusCode, Transport, Url};
use azure_identity::{ClientSecretCredential, ClientSecretCredentialOptions, DeveloperToolsCredential, ManagedIdentityCredential, WorkloadIdentityCredential};
use futures::Stream;
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::cache::Cache;
use crate::errors::{Answer, ProviderError};
use crate::http::{continuation, pages, parse};
use crate::provider::{Operation, Provider};

// --- [MODULES] -------------------------------------------------------------------------

mod operations;
mod resources;

pub use operations::is_pending;
pub use resources::{COMPUTE_API, DISK_API, InterfaceAddress, NETWORK_API, NetworkInterface, Page, Reference, Resource, Revision, Sku, identified_url, resource_url};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

const ENDPOINT: &str = "https://management.azure.com/";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(&'credential str),
    ClientSecret { tenant: &'credential str, client: &'credential str, secret: &'credential str },
    Environment,
}

#[derive(Debug, Clone)]
pub struct Client(Arc<Connection>);

#[derive(Debug)]
struct Connection {
    queries: Pipeline,
    mutations: Pipeline,
    bearer: Option<Secret>,
    endpoint: Url,
    cache: Cache,
}

impl Client {
    pub fn connect(credential: Credential<'_>, authority_host: Option<&str>) -> Result<Self, ProviderError> {
        let cloud = cloud(authority_host.map_or_else(|| env::var("AZURE_AUTHORITY_HOST").unwrap_or_default(), str::to_owned).as_str())?;
        let endpoint = Url::parse(cloud.endpoint().unwrap_or(ENDPOINT)).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
        let scope = cloud.default_scope().map_err(ProviderError::sdk(PROVIDER, "select the token scope"))?;
        let provider: Option<Arc<dyn TokenCredential>> = match credential {
            Credential::AccessToken(_) => None,
            Credential::ClientSecret { tenant, client, secret } => {
                let options = ClientSecretCredentialOptions { client_options: ClientOptions { cloud: Some(Arc::new(cloud)), ..ClientOptions::default() } };
                ClientSecretCredential::new(tenant, client.to_owned(), Secret::new(secret.to_owned()), Some(options))
                    .map(|held| Some(held as Arc<dyn TokenCredential>))
                    .map_err(ProviderError::sdk(PROVIDER, "build client credential"))?
            }
            Credential::Environment => Some(environment()?),
        };
        let bearer = match credential {
            Credential::AccessToken(token) => Some(Secret::new(token.to_owned())),
            Credential::ClientSecret { .. } | Credential::Environment => None,
        };
        let authorization = provider.map(|provider| Arc::new(BearerTokenAuthorizationPolicy::new(provider, [scope])) as Arc<dyn Policy>);
        let transport = Transport::new(Arc::new(crate::http::client()?));
        let pipeline =
            |retry| Pipeline::new(None, None, ClientOptions { transport: Some(transport.clone()), retry, ..ClientOptions::default() }, Vec::new(), authorization.iter().cloned().collect(), None);
        Ok(Self(Arc::new(Connection { queries: pipeline(RetryOptions::default()), mutations: pipeline(RetryOptions::none()), bearer, endpoint, cache: Cache::default() })))
    }

    async fn exchange(&self, mut request: Request, context: &Context<'_>) -> azure_core::Result<RawResponse> {
        *request.url_mut() = self.locate(request.url())?;
        let operation = format!("{} {}", request.method(), request.url());
        if let Some(token) = &self.0.bearer {
            request.insert_header(AUTHORIZATION, format!("Bearer {}", token.secret()));
        }
        let pipeline = match request.method() {
            Method::Get | Method::Head => &self.0.queries,
            _ => &self.0.mutations,
        };
        pipeline.send(context, &mut request, None).await.map_err(|error| error.with_context_fn(|| operation))
    }

    fn locate(&self, url: &Url) -> azure_core::Result<Url> {
        let mut located = url.clone();
        let is_at = |endpoint: &Url| url.origin() == endpoint.origin() && url.username().is_empty() && url.password().is_none();
        (is_at(&self.0.endpoint) || is_at(&Url::parse(ENDPOINT)?) && located.set_host(self.0.endpoint.host_str()).is_ok())
            .then_some(located)
            .ok_or_else(|| azure_core::Error::with_message(ErrorKind::DataConversion, format!("invalid Azure Resource Manager endpoint {url}")))
    }

    // --- [QUERIES]

    pub async fn send(&self, request: Request) -> Result<RawResponse, ProviderError> {
        self.exchange(request, &Context::default()).await.map_err(ProviderError::sdk(PROVIDER, "read the Azure resource"))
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
        let client = self.clone();
        pages(PROVIDER, first, async move |url: Url| {
            let mut page = client.get(url.clone()).await?;
            let next = next(&mut page).map(|link| continuation(PROVIDER, &url, &link)).transpose()?.flatten();
            Ok((page, next))
        })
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
        let mut request = Request::new(self.locate(url).map_err(ProviderError::sdk(PROVIDER, operation))?, method);
        match revision {
            Some(Revision::New) => request.insert_header(HeaderName::from_static("if-none-match"), "*"),
            Some(Revision::Match(etag)) => request.insert_header(IF_MATCH, etag.to_owned()),
            None => {}
        }
        body.map(|body| request.set_json(body)).transpose().map_err(ProviderError::sdk(PROVIDER, "encode the resource change"))?;
        let context = Context::new().with_value(ClientRequestId::new(attempt.to_string()));
        match self.exchange(request, &context).await {
            Err(error) if method == Method::Delete && error.http_status() == Some(StatusCode::NotFound) => Ok(None),
            Err(error) => Err(ProviderError::sdk(PROVIDER, operation)(error).mutation()),
            Ok(response) => operations::started(method, url, &response).map_err(ProviderError::unconfirmed),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode<T: DeserializeOwned>(response: &RawResponse) -> Result<T, ProviderError> { parse(response.body().as_ref()).map_err(ProviderError::sdk(PROVIDER, "decode the Azure resource")) }

fn environment() -> Result<Arc<dyn TokenCredential>, ProviderError> {
    Ok(match () {
        () if env::var_os("AZURE_FEDERATED_TOKEN_FILE").is_some() => WorkloadIdentityCredential::new(None).map_err(ProviderError::sdk(PROVIDER, "use workload identity"))?,
        () if ["IDENTITY_ENDPOINT", "MSI_ENDPOINT"].into_iter().any(|name| env::var_os(name).is_some())
            || env::var("AZURE_TOKEN_CREDENTIALS").is_ok_and(|value| value.eq_ignore_ascii_case("ManagedIdentityCredential")) =>
            ManagedIdentityCredential::new(None).map_err(ProviderError::sdk(PROVIDER, "use managed identity"))?,
        () => DeveloperToolsCredential::new(None).map_err(ProviderError::sdk(PROVIDER, "use Azure developer credentials"))?,
    })
}

fn cloud(authority: &str) -> Result<CloudConfiguration, ProviderError> {
    match authority.trim_start_matches("https://").trim_end_matches('/') {
        "" | "login.microsoftonline.com" => Ok(CloudConfiguration::AzurePublic),
        "login.microsoftonline.us" => Ok(CloudConfiguration::AzureGovernment),
        "login.chinacloudapi.cn" | "login.partner.microsoftonline.cn" => Ok(CloudConfiguration::AzureChina),
        host => Err(ProviderError::configuration(PROVIDER, host, "it names no known Azure authority host")),
    }
}

pub(crate) fn answer(source: &(dyn error::Error + 'static)) -> Option<Answer> {
    let failure = source.downcast_ref::<azure_core::Error>()?;
    let code = match failure.kind() {
        ErrorKind::HttpResponse { error_code, .. } => error_code.clone(),
        _ => None,
    };
    let status = failure.http_status().map(u16::from).and_then(|status| reqwest::StatusCode::from_u16(status).ok());
    Some(Answer { status, code, unsent: matches!(failure.kind(), ErrorKind::Connection | ErrorKind::Credential) })
}
