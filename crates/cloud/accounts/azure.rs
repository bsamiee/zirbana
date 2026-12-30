use core::error;
use std::sync::Arc;

use azure_core::credentials::TokenCredential;
use azure_core::error::{Error, ErrorKind, ErrorResponse};
use azure_core::{cloud::resource_manager::CloudConfigurationExt, http::ClientOptions};
use futures::Stream;
use reqwest::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
#[cfg(feature = "azure-key-vault")]
use secrecy::SecretString;
use serde::{Serialize, de::DeserializeOwned};
use uuid::Uuid;

use self::credentials::Login;
use self::operations::started;
use self::resources::Page;
use crate::errors::{Answer, ProviderError, present};
use crate::http::{self, Cache, Response, parse};
use crate::operations::Operation;
use crate::polling::{Limits, uncontended};
use crate::provider::Provider;

// --- [MODULES] -------------------------------------------------------------------------

mod credentials;
mod operations;
mod resources;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

pub const STORAGE_SCOPE: &str = "https://storage.azure.com/.default";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    credential: Arc<dyn TokenCredential>,
    storage_domain: Arc<str>,
    pub cache: Cache,
}

impl Client {
    pub fn connect(credential: Credential<'_>, authority_host: Option<&str>) -> Result<Self, ProviderError> {
        let cloud = credential.cloud(authority_host)?;
        let endpoint = Url::parse(cloud.endpoint().unwrap_or_default()).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
        let scope = cloud.default_scope().map_err(ProviderError::sdk(PROVIDER, "select the token scope"))?.into_owned();
        let audience = cloud.audience().map_err(ProviderError::sdk(PROVIDER, "read the domains of the cloud"))?;
        let storage_domain = audience.trim_start_matches("https://management.").trim_end_matches('/').into();
        let credential = credential.connect(ClientOptions { cloud: Some(Arc::new(cloud)), ..ClientOptions::default() })?;
        let api = http::Client::new(PROVIDER, http::client()?, endpoint)?.issued(Arc::new(Login { credential: Arc::clone(&credential), scope }));
        Ok(Self { api, credential, storage_domain, cache: Cache::default() })
    }

    pub async fn token(&self, scope: &str) -> Result<String, ProviderError> {
        self.credential.get_token(&[scope], None).await.map(|issued| issued.token.secret().to_owned()).map_err(ProviderError::sdk(PROVIDER, "issue an access token"))
    }

    #[must_use]
    pub fn credential(&self) -> Arc<dyn TokenCredential> { Arc::clone(&self.credential) }

    #[must_use]
    pub fn blob_endpoint(&self, account: &str) -> String { format!("https://{account}.blob.{}", self.storage_domain) }

    #[cfg(feature = "azure-key-vault")]
    pub async fn secret(&self, vault: &Url, name: &str, version: Option<&str>) -> Result<Option<crate::SecretVersion<SecretString>>, ProviderError> {
        let vault = vault.as_str();
        let client = self
            .cache
            .get(vault, async || azure_security_keyvault_secrets::SecretClient::new(vault, self.credential(), None).map(Arc::new).map_err(ProviderError::sdk(PROVIDER, "open Key Vault")))
            .await?;
        let options = azure_security_keyvault_secrets::models::SecretClientGetSecretOptions { secret_version: version.map(str::to_owned), ..Default::default() };
        let answer = client.get_secret(name, Some(options)).await.map_err(ProviderError::sdk(PROVIDER, "read a Key Vault secret"));
        present(answer)?
            .map(|response| {
                let secret = response.into_model().map_err(ProviderError::sdk(PROVIDER, "decode the Key Vault secret"))?;
                secret.value.map(|value| crate::SecretVersion { value: SecretString::from(value), version: secret.id }).ok_or_else(|| ProviderError::Unusable {
                    provider: PROVIDER,
                    defect: "no secret value",
                    resource: name.to_owned(),
                })
            })
            .transpose()
    }

    // --- [QUERIES]

    async fn read(&self, link: &str) -> Result<Response, ProviderError> { self.api.send(self.api.to(Method::GET, link)?).await?.accepted() }

    pub async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>, ProviderError> { visible(self.read(url.as_str()).await.and_then(Response::decode)) }

    pub async fn resource<P: DeserializeOwned>(&self, url: &Url) -> Result<Option<Resource<P>>, ProviderError> {
        let Some(response) = visible(self.read(url.as_str()).await)? else { return Ok(None) };
        let header = response.headers.get(ETAG).and_then(|etag| etag.to_str().ok()).map(str::to_owned);
        response.decode::<Resource<P>>().map(|found| Some(Resource { etag: found.etag.or(header), ..found }))
    }

    pub async fn query(&self, link: &str, body: &impl Serialize) -> Result<Response, ProviderError> { self.api.query(self.api.to(Method::POST, link)?.json(body)).await?.accepted() }

    pub fn rows<T: DeserializeOwned + Send + 'static>(&self, first: Url) -> impl Stream<Item = Result<T, ProviderError>> { self.api.follow(first, |page: Page<T>| (page.value, page.next_link)) }

    // --- [CHANGES]

    pub async fn change(&self, method: Method, url: &Url, revision: Option<Revision<'_>>, attempt: Uuid, body: Option<&(impl Serialize + Sync)>) -> Result<Option<Operation>, ProviderError> {
        let send = async || {
            let request = self.api.to(method.clone(), url.as_str())?.header("x-ms-client-request-id", attempt.to_string());
            let request = match revision {
                Some(Revision::New) => request.header(IF_NONE_MATCH, "*"),
                Some(Revision::Match(etag)) => request.header(IF_MATCH, etag),
                None => request,
            };
            self.api.send(body.into_iter().fold(request, RequestBuilder::json)).await.and_then(Response::accepted)
        };
        let answer = uncontended(Limits::default(), |error| matches!(code(error).as_deref(), Some("AnotherOperationInProgress" | "ServerIsBusy")), send).await;
        let answer = if method == Method::DELETE { visible(answer) } else { answer.map(Some) };
        answer.map_err(ProviderError::mutation)?.map_or(Ok(None), |response| started(&method, &response).map_err(ProviderError::unconfirmed))
    }

    pub async fn tag(&self, resource: &Url, operation: &'static str, tags: &(impl Serialize + Sync), attempt: Uuid) -> Result<(), ProviderError> {
        let mut url = resource.clone();
        url.path_segments_mut().map_err(|()| ProviderError::incomplete(PROVIDER, resource))?.extend(["providers", "Microsoft.Resources", "tags", "default"]);
        url.query_pairs_mut().clear().append_pair("api-version", "2021-04-01");
        let body = serde_json::json!({ "operation": operation, "properties": { "tags": tags } });
        self.change(Method::PATCH, &url, None, attempt, Some(&body)).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn location_name(region: &str) -> String { crate::provider::azure_name(region).collect() }

fn visible<T>(answer: Result<T, ProviderError>) -> Result<Option<T>, ProviderError> {
    match answer {
        Err(error) if code(&error).as_deref() == Some("SubscriptionNotFound") => Err(error),
        answer => present(answer),
    }
}

fn code(error: &ProviderError) -> Option<String> {
    let ProviderError::Answered { body, .. } = error else { return None };
    parse::<ErrorResponse>(body.as_bytes()).ok()?.error?.code
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    match cause.downcast_ref::<Error>()?.kind() {
        ErrorKind::HttpResponse { status, raw_response, .. } =>
            Some(Answer { status: StatusCode::from_u16(u16::from(*status)).ok(), after: http::retry_after(|name| raw_response.as_ref()?.headers().get_optional_str(&name.into())), .. }),
        ErrorKind::Credential => Some(Answer::unissued(true)),
        ErrorKind::Connection => Some(Answer::unissued(false)),
        _ => None,
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use credentials::Credential;
pub use operations::{failure, is_pending};
pub use resources::{
    COMPUTE_API, DISK_API, DeleteOption, InterfaceAddress, InterfaceSettings, NETWORK_API, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, PUBLIC_ADDRESSES, Reference, Resource, ResourceId,
    ResourceIndex, ResourceType, Revision, Sku, Subscription, VIRTUAL_MACHINES,
};
