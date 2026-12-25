use core::error;
use core::time::Duration;
use std::env;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use azure_core::cloud::CloudConfiguration;
use azure_core::cloud::resource_manager::CloudConfigurationExt;
use azure_core::credentials::{AccessToken, Secret, TokenCredential, TokenRequestOptions};
use azure_core::error::{Error, ErrorKind};
use azure_core::http::{ClientOptions, Method, Url};
use azure_core::time::OffsetDateTime;
use azure_identity::{
    ClientAssertionCredentialOptions, ClientSecretCredential, ClientSecretCredentialOptions, DeveloperToolsCredential, ManagedIdentityCredential, ManagedIdentityCredentialOptions,
    UserAssignedId, WorkloadIdentityCredential, WorkloadIdentityCredentialOptions,
};
use backon::{ExponentialBuilder, Retryable};
use futures::future::BoxFuture;
use futures::{FutureExt, Stream, TryStreamExt, stream};
use reqwest::RequestBuilder;
use reqwest::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::cache::Cache;
use crate::errors::{Answer, ProviderError, causes, present};
use crate::http::{self, Grant, Issuer, Response, linked, stating};
use crate::provider::{Operation, Provider};

// --- [MODULES] -------------------------------------------------------------------------

mod operations;
mod resources;
mod subscription;

pub use operations::is_pending;
use resources::Page;
pub use resources::{COMPUTE_API, DISK_API, InterfaceAddress, NETWORK_API, NetworkInterface, Reference, Resource, ResourceId, Revision, Sku, SystemData, identified_url, resource_url};
pub use subscription::{ResourceType, Subscription, failure};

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
    api: http::Client,
    endpoint: Url,
    login: Arc<Login>,
    cache: Cache,
}

#[derive(Debug)]
struct Login {
    credential: Arc<dyn TokenCredential>,
    scope: String,
}

impl Login {
    async fn token(&self, scope: &str) -> Result<AccessToken, ProviderError> { self.credential.get_token(&[scope], None).await.map_err(ProviderError::sdk(PROVIDER, "issue an access token")) }
}

#[async_trait]
impl Issuer for Login {
    async fn issue(&self) -> Result<Grant, ProviderError> {
        let issued = self.token(&self.scope).await?;
        Grant::new(PROVIDER, "Bearer", issued.token.secret(), Some((issued.expires_on - OffsetDateTime::now_utc()).try_into().unwrap_or_default()))
    }
}

impl Client {
    pub fn connect(credential: Credential<'_>, authority_host: Option<&str>) -> Result<Self, ProviderError> {
        let cloud = cloud(authority_host.map_or_else(|| env::var("AZURE_AUTHORITY_HOST").unwrap_or_default(), str::to_owned).as_str())?;
        let endpoint = Url::parse(cloud.endpoint().unwrap_or(ENDPOINT)).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
        let scope = cloud.default_scope().map_err(ProviderError::sdk(PROVIDER, "select the token scope"))?.into_owned();
        let client_options = ClientOptions { cloud: Some(Arc::new(cloud)), ..ClientOptions::default() };
        let credential: Arc<dyn TokenCredential> = match credential {
            Credential::AccessToken(token) => Arc::new(IssuedToken(Secret::new(token.to_owned()))),
            Credential::ClientSecret { tenant, client, secret } => client_secret(client_options, tenant, client, secret)?,
            Credential::WorkloadIdentity { tenant, client, token_file } => workload_identity(client_options, Some((tenant, client, token_file)))?,
            Credential::Environment => environment(client_options)?,
        };
        let login = Arc::new(Login { credential, scope });
        let api = http::Client::new(PROVIDER, http::client()?, endpoint.clone())?.issued(Arc::clone(&login) as Arc<dyn Issuer>);
        Ok(Self(Arc::new(Connection { api, endpoint, login, cache: Cache::default() })))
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

    pub async fn token(&self, scope: &str) -> Result<String, ProviderError> { self.0.login.token(scope).await.map(|issued| issued.token.secret().to_owned()) }

    #[must_use]
    pub fn blob_endpoint(&self, account: &str) -> String {
        let cloud = match self.0.endpoint.host_str().and_then(|host| host.strip_prefix("management.")) {
            None | Some("azure.com") => "windows.net",
            Some(cloud) => cloud,
        };
        format!("https://{account}.blob.core.{cloud}")
    }

    fn request(&self, method: reqwest::Method, url: Url) -> Result<RequestBuilder, ProviderError> { Ok(self.0.api.at(method, self.resolve_url(url)?)) }

    // --- [QUERIES]

    fn read(&self, url: Url) -> BoxFuture<'_, Result<Response, ProviderError>> { async { self.0.api.send(self.request(reqwest::Method::GET, url)?).await?.accepted() }.boxed() }

    pub async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, ProviderError> { self.read(url).await?.decode() }

    pub async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>, ProviderError> { present(self.get(url.clone()).await) }

    pub async fn resource<P: DeserializeOwned>(&self, url: &Url) -> Result<Option<Resource<P>>, ProviderError> {
        let Some(response) = present(self.read(url.clone()).await)? else { return Ok(None) };
        let header = response.headers.get(ETAG).and_then(|etag| etag.to_str().ok()).map(str::to_owned);
        response.decode::<Resource<P>>().map(|found| Some(Resource { etag: found.etag.or(header), ..found }))
    }

    pub async fn query(&self, url: Url, body: &impl Serialize) -> Result<Response, ProviderError> { self.0.api.query(self.request(reqwest::Method::POST, url)?.json(body)).await?.accepted() }

    pub fn list<T: DeserializeOwned + Send + 'static>(&self, first: Url) -> impl Stream<Item = Result<T, ProviderError>> {
        let pages = linked(PROVIDER, self.resolve_url(first), str::eq_ignore_ascii_case, |page: &mut Page<T>| page.next_link.take(), |url| self.get(url).boxed());
        pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok))).try_flatten()
    }

    pub async fn cached<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        self.0.cache.get(PROVIDER, key, load).await
    }

    // --- [CHANGES]

    pub async fn change(&self, method: Method, url: &Url, revision: Option<Revision<'_>>, attempt: Uuid, body: Option<&impl Serialize>) -> Result<Option<Operation>, ProviderError> {
        let native = method.as_str().parse::<reqwest::Method>().map_err(ProviderError::sdk(PROVIDER, "name the request's method"))?;
        let send = async || {
            let request = self.request(native.clone(), url.clone())?.header("x-ms-client-request-id", attempt.to_string());
            let request = match revision {
                Some(Revision::New) => request.header(IF_NONE_MATCH, "*"),
                Some(Revision::Match(etag)) => request.header(IF_MATCH, etag),
                None => request,
            };
            self.0.api.send(stating(request, body)).await.and_then(Response::accepted)
        };
        let waits = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(10)).with_total_delay(Some(Duration::from_mins(2)));
        let answer = send
            .retry(waits)
            .when(|error| matches!(error, ProviderError::Answered { body: answer, .. } if ["AnotherOperationInProgress", "ServerIsBusy"].iter().any(|code| answer.contains(code))))
            .await;
        let answer = if method == Method::Delete { present(answer) } else { answer.map(Some) };
        answer.map_err(ProviderError::mutation)?.map_or(Ok(None), |response| operations::started(method, &response).map_err(ProviderError::unconfirmed))
    }

    pub async fn tag(&self, resource: &Url, operation: &'static str, tags: &impl Serialize, attempt: Uuid) -> Result<(), ProviderError> {
        let mut url = resource.clone();
        url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, resource))?.extend(["providers", "Microsoft.Resources", "tags", "default"]);
        url.query_pairs_mut().clear().append_pair("api-version", "2021-04-01");
        let body = serde_json::json!({ "operation": operation, "properties": { "tags": tags } });
        self.change(Method::Patch, &url, None, attempt, Some(&body)).await.map(drop)
    }
}

#[derive(Debug)]
struct IssuedToken(Secret);

#[async_trait]
impl TokenCredential for IssuedToken {
    async fn get_token(&self, _: &[&str], _: Option<TokenRequestOptions<'_>>) -> azure_core::Result<AccessToken> {
        Ok(AccessToken::new(self.0.clone(), OffsetDateTime::now_utc() + Duration::from_hours(1)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn environment(client_options: ClientOptions) -> Result<Arc<dyn TokenCredential>, ProviderError> {
    let stated = |name: &str| env::var(name).ok().filter(|value| !value.is_empty());
    let selected = stated("AZURE_TOKEN_CREDENTIALS");
    let is_selected = |credential: &str| selected.as_ref().is_some_and(|selected| ["prod", credential].into_iter().any(|name| selected.eq_ignore_ascii_case(name)));
    let is_tried = |credential: &str| selected.is_none() || is_selected(credential);
    Ok(match ["AZURE_TENANT_ID", "AZURE_CLIENT_ID", "AZURE_CLIENT_SECRET"].map(stated) {
        [Some(tenant), Some(client), Some(secret)] if is_tried("EnvironmentCredential") => client_secret(client_options, &tenant, &client, &secret)?,
        _ if is_tried("WorkloadIdentityCredential") && stated("AZURE_FEDERATED_TOKEN_FILE").is_some() => workload_identity(client_options, None)?,
        [_, client, _] if is_selected("ManagedIdentityCredential") || selected.is_none() && stated("IDENTITY_ENDPOINT").is_some() => {
            let options = ManagedIdentityCredentialOptions { user_assigned_id: client.map(UserAssignedId::ClientId), client_options };
            ManagedIdentityCredential::new(Some(options)).map_err(ProviderError::sdk(PROVIDER, "use managed identity"))?
        }
        _ => DeveloperToolsCredential::new(None).map_err(ProviderError::sdk(PROVIDER, "use Azure developer credentials"))?,
    })
}

fn client_secret(client_options: ClientOptions, tenant: &str, client: &str, secret: &str) -> Result<Arc<dyn TokenCredential>, ProviderError> {
    let options = ClientSecretCredentialOptions { client_options };
    Ok(ClientSecretCredential::new(tenant, client.to_owned(), Secret::new(secret.to_owned()), Some(options)).map_err(ProviderError::sdk(PROVIDER, "build client credential"))?)
}

fn workload_identity(client_options: ClientOptions, settings: Option<(&str, &str, &Path)>) -> Result<Arc<dyn TokenCredential>, ProviderError> {
    let (tenant_id, client_id, token_file_path) = settings.map_or_default(|(tenant, client, path)| (Some(tenant.to_owned()), Some(client.to_owned()), Some(path.to_path_buf())));
    let options = WorkloadIdentityCredentialOptions { credential_options: ClientAssertionCredentialOptions { client_options }, tenant_id, client_id, token_file_path, ..Default::default() };
    Ok(WorkloadIdentityCredential::new(Some(options)).map_err(ProviderError::sdk(PROVIDER, "use workload identity"))?)
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let failure = cause.downcast_ref::<Error>()?;
    let origin = causes(failure).filter_map(<dyn error::Error>::downcast_ref::<Error>).last().unwrap_or(failure);
    Some(match origin.kind() {
        ErrorKind::Credential => Answer::unissued(true),
        ErrorKind::HttpResponse { status, .. } => Answer::unissued(matches!(u16::from(*status), 400 | 401 | 403)),
        _ => Answer::unissued(false),
    })
}

fn cloud(authority: &str) -> Result<CloudConfiguration, ProviderError> {
    match authority.trim_start_matches("https://").trim_end_matches('/') {
        "" | "login.microsoftonline.com" => Ok(CloudConfiguration::AzurePublic),
        "login.microsoftonline.us" => Ok(CloudConfiguration::AzureGovernment),
        "login.chinacloudapi.cn" | "login.partner.microsoftonline.cn" => Ok(CloudConfiguration::AzureChina),
        host => Err(PROVIDER.refuse(host, "it names no known Azure authority host")),
    }
}
