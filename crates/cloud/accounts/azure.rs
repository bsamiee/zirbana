use core::{error, time::Duration};
use std::{env, path::Path, sync::Arc};

use async_trait::async_trait;
use azure_core::credentials::{AccessToken, Secret, TokenCredential, TokenRequestOptions};
use azure_core::error::{Error, ErrorKind};
use azure_core::http::poller::PollerStatus;
use azure_core::http::{ClientMethodOptions, ClientOptions, Method, Url};
use azure_core::time::OffsetDateTime;
use azure_core::{cloud::CloudConfiguration, cloud::resource_manager::CloudConfigurationExt};
use azure_identity::{
    ClientAssertion, ClientAssertionCredential, ClientAssertionCredentialOptions, ClientSecretCredential, ClientSecretCredentialOptions, DeveloperToolsCredential, ManagedIdentityCredential,
    ManagedIdentityCredentialOptions, UserAssignedId, WorkloadIdentityCredential, WorkloadIdentityCredentialOptions,
};
use backon::{ExponentialBuilder, Retryable};
use futures::Stream;
use reqwest::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use resources::Page;
#[cfg(feature = "azure-key-vault")]
use secrecy::SecretString;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use uuid::Uuid;

use crate::errors::{Answer, ProviderError, present};
use crate::github::Identity;
use crate::http::{self, Grant, Issuer, Response, parse};
use crate::provider::{Operation, Provider};
use crate::supplier::Cache;

// --- [MODULES] -------------------------------------------------------------------------

mod resources;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug, Clone, Copy)]
pub enum Credential<'credential> {
    AccessToken(#[debug(skip)] &'credential str),
    ClientSecret {
        tenant: &'credential str,
        client: &'credential str,
        #[debug(skip)]
        secret: &'credential str,
    },
    WorkloadIdentity {
        tenant: &'credential str,
        client: &'credential str,
        token_file: &'credential Path,
    },
    GitHub {
        tenant: &'credential str,
        client: &'credential str,
        audience: Option<&'credential str>,
        identity: &'credential Identity,
    },
    ManagedIdentity {
        client: Option<&'credential str>,
    },
    Environment,
}

#[derive(Debug, Clone)]
pub struct Client {
    api: http::Client,
    login: Arc<Login>,
    pub cache: Cache,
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
        let stated = |name: &str| env::var(name).ok().filter(|value| !value.trim().is_empty());
        let authority_host = authority_host.filter(|host| !host.trim().is_empty());
        let ambient = match (credential, authority_host) {
            (Credential::Environment, None) => stated("AZURE_AUTHORITY_HOST"),
            _ => None,
        };
        let cloud = authority_host.or(ambient.as_deref()).map_or(Ok(CloudConfiguration::AzurePublic), cloud)?;
        let endpoint = Url::parse(cloud.endpoint().unwrap_or_default()).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
        let scope = cloud.default_scope().map_err(ProviderError::sdk(PROVIDER, "select the token scope"))?.into_owned();
        let client_options = ClientOptions { cloud: Some(Arc::new(cloud)), ..ClientOptions::default() };
        let variables;
        let credential = match credential {
            Credential::Environment => {
                let selected = stated("AZURE_TOKEN_CREDENTIALS").unwrap_or_default();
                let is_tried = |name: &str| selected.is_empty() || selected.eq_ignore_ascii_case("prod") || selected.eq_ignore_ascii_case(name);
                variables = ["AZURE_TENANT_ID", "AZURE_CLIENT_ID", "AZURE_CLIENT_SECRET", "AZURE_FEDERATED_TOKEN_FILE"].map(stated);
                match variables.each_ref().map(Option::as_deref) {
                    [Some(tenant), Some(client), Some(secret), _] if is_tried("environmentcredential") => Credential::ClientSecret { tenant, client, secret },
                    [tenant, client, _, Some(token_file)] if is_tried("workloadidentitycredential") => {
                        let (tenant, client) = tenant.zip(client).ok_or_else(|| PROVIDER.refuse(token_file, "a workload identity needs AZURE_TENANT_ID and AZURE_CLIENT_ID beside its token file"))?;
                        Credential::WorkloadIdentity { tenant, client, token_file: Path::new(token_file) }
                    }
                    [_, client, ..] if is_tried("managedidentitycredential") && (!selected.is_empty() || stated("IDENTITY_ENDPOINT").is_some()) => Credential::ManagedIdentity { client },
                    _ => Credential::Environment,
                }
            }
            explicit => explicit,
        };
        let credential: Arc<dyn TokenCredential> = match credential {
            Credential::AccessToken(token) => Arc::new(IssuedToken(Secret::new(token.to_owned()))),
            Credential::ClientSecret { tenant, client, secret } => {
                let options = ClientSecretCredentialOptions { client_options };
                ClientSecretCredential::new(tenant, client.to_owned(), Secret::new(secret.to_owned()), Some(options)).map_err(ProviderError::sdk(PROVIDER, "build client credential"))?
            }
            Credential::WorkloadIdentity { tenant, client, token_file } => {
                let ([tenant_id, client_id], token_file_path) = ([tenant, client].map(|id| Some(id.to_owned())), Some(token_file.to_path_buf()));
                let credential_options = ClientAssertionCredentialOptions { client_options };
                let options = WorkloadIdentityCredentialOptions { credential_options, tenant_id, client_id, token_file_path, ..Default::default() };
                WorkloadIdentityCredential::new(Some(options)).map_err(ProviderError::sdk(PROVIDER, "use workload identity"))?
            }
            Credential::GitHub { tenant, client, audience, identity } => {
                let assertion = GitHubAssertion { identity: identity.clone(), audience: audience.filter(|value| !value.trim().is_empty()).unwrap_or("api://AzureADTokenExchange").to_owned() };
                let options = ClientAssertionCredentialOptions { client_options };
                ClientAssertionCredential::new(tenant.to_owned(), client.to_owned(), assertion, Some(options)).map_err(ProviderError::sdk(PROVIDER, "use GitHub workload identity"))?
            }
            Credential::ManagedIdentity { client } => {
                let options = ManagedIdentityCredentialOptions { user_assigned_id: client.map(|client| UserAssignedId::ClientId(client.to_owned())), client_options };
                ManagedIdentityCredential::new(Some(options)).map_err(ProviderError::sdk(PROVIDER, "use managed identity"))?
            }
            Credential::Environment => DeveloperToolsCredential::new(None).map_err(ProviderError::sdk(PROVIDER, "use Azure developer credentials"))?,
        };
        let login = Arc::new(Login { credential, scope });
        let api = http::Client::new(PROVIDER, http::client()?, endpoint)?.issued(login.clone());
        Ok(Self { api, login, cache: Cache::default() })
    }

    pub async fn token(&self, scope: &str) -> Result<String, ProviderError> { self.login.token(scope).await.map(|issued| issued.token.secret().to_owned()) }

    #[must_use]
    pub fn credential(&self) -> Arc<dyn TokenCredential> { Arc::clone(&self.login.credential) }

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

    #[must_use]
    pub fn blob_endpoint(&self, account: &str) -> String {
        let cloud = match self.api.endpoint.host_str().and_then(|host| host.strip_prefix("management.")) {
            None | Some("azure.com") => "windows.net",
            Some(cloud) => cloud,
        };
        format!("https://{account}.blob.core.{cloud}")
    }

    // --- [QUERIES]

    async fn read(&self, link: &str) -> Result<Response, ProviderError> { self.api.send(self.api.to(reqwest::Method::GET, link)?).await?.accepted() }

    pub async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>, ProviderError> { visible(self.read(url.as_str()).await.and_then(Response::decode)) }

    pub async fn resource<P: DeserializeOwned>(&self, url: &Url) -> Result<Option<Resource<P>>, ProviderError> {
        let Some(response) = visible(self.read(url.as_str()).await)? else { return Ok(None) };
        let header = response.headers.get(ETAG).and_then(|etag| etag.to_str().ok()).map(str::to_owned);
        response.decode::<Resource<P>>().map(|found| Some(Resource { etag: found.etag.or(header), ..found }))
    }

    pub async fn query(&self, link: &str, body: &impl Serialize) -> Result<Response, ProviderError> { self.api.query(self.api.to(reqwest::Method::POST, link)?.json(body)).await?.accepted() }

    pub fn list<T: DeserializeOwned + Send + 'static>(&self, first: Url) -> impl Stream<Item = Result<T, ProviderError>> { self.api.follow(first, |page: Page<T>| (page.value, page.next_link)) }

    // --- [CHANGES]

    pub async fn change(&self, method: Method, url: &Url, revision: Option<Revision<'_>>, attempt: Uuid, body: Option<&impl Serialize>) -> Result<Option<Operation>, ProviderError> {
        let native = method.as_str().parse::<reqwest::Method>().map_err(ProviderError::sdk(PROVIDER, "name the request's method"))?;
        let send = async || {
            let request = self.api.to(native.clone(), url.as_str())?.header("x-ms-client-request-id", attempt.to_string());
            let request = match revision {
                Some(Revision::New) => request.header(IF_NONE_MATCH, "*"),
                Some(Revision::Match(etag)) => request.header(IF_MATCH, etag),
                None => request,
            };
            self.api.send(body.into_iter().fold(request, reqwest::RequestBuilder::json)).await.and_then(Response::accepted)
        };
        let waits = ExponentialBuilder::default().with_jitter().without_max_times().with_max_delay(Duration::from_secs(10)).with_total_delay(Some(Duration::from_mins(2)));
        let answer = send
            .retry(waits)
            .when(|error| matches!(error, ProviderError::Answered { body: answer, .. } if ["AnotherOperationInProgress", "ServerIsBusy"].iter().any(|code| answer.contains(code))))
            .await;
        let answer = if method == Method::Delete { visible(answer) } else { answer.map(Some) };
        answer.map_err(ProviderError::mutation)?.map_or(Ok(None), |response| started(method, &response).map_err(ProviderError::unconfirmed))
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

#[derive(Debug)]
struct GitHubAssertion {
    identity: Identity,
    audience: String,
}

#[async_trait]
impl ClientAssertion for GitHubAssertion {
    async fn secret(&self, _: Option<ClientMethodOptions<'_>>) -> azure_core::Result<String> { self.identity.token(&self.audience).await.map_err(|source| Error::new(ErrorKind::Credential, source)) }
}

#[async_trait]
impl TokenCredential for IssuedToken {
    async fn get_token(&self, _: &[&str], _: Option<TokenRequestOptions<'_>>) -> azure_core::Result<AccessToken> {
        Ok(AccessToken::new(self.0.clone(), OffsetDateTime::now_utc() + Duration::from_hours(1)))
    }
}

#[derive(Default, Deserialize)]
struct OperationResponse {
    status: Option<PollerStatus>,
    #[serde(default)]
    properties: Value,
    #[serde(default)]
    error: Value,
}

impl OperationResponse {
    fn of(response: &Response) -> Result<Self, ProviderError> {
        if response.body.is_empty() { Ok(Self::default()) } else { parse(&response.body).map_err(ProviderError::sdk(PROVIDER, "decode the Azure operation")) }
    }

    fn state(&self) -> Option<PollerStatus> { self.status.clone().or_else(|| provisioning(&self.properties)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn started(method: Method, response: &Response) -> Result<Option<Operation>, ProviderError> {
    let request = &*response.call.endpoint;
    let header = |name| response.headers.get(name)?.to_str().ok().map(str::trim).filter(|link| !link.is_empty());
    let followed = |url: &Url| Some(Operation::new(PROVIDER, url.as_str().into()));
    if let Some(link) = ["azure-asyncoperation", "operation-location", "location"].into_iter().find_map(header) {
        let mut url = request.join(link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
        let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
        if let (None, Some(version)) = (version(&url), version(request)) {
            url.query_pairs_mut().append_pair("api-version", &version);
        }
        return Ok(followed(&url));
    }
    let is_accepted = response.status == reqwest::StatusCode::ACCEPTED;
    match method {
        Method::Put | Method::Patch if is_accepted || OperationResponse::of(response)?.state().as_ref().is_some_and(is_pending) => Ok(followed(request)),
        _ if is_accepted => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        _ => Ok(None),
    }
}

fn provisioning(properties: &Value) -> Option<PollerStatus> { PollerStatus::deserialize(properties.get("provisioningState")?).ok() }

#[must_use]
pub const fn is_pending(status: &PollerStatus) -> bool { matches!(status, PollerStatus::InProgress | PollerStatus::UnknownValue(_)) }

fn visible<T>(answer: Result<T, ProviderError>) -> Result<Option<T>, ProviderError> {
    let is_unseen = |error: &ProviderError| matches!(error, ProviderError::Answered { body, .. } if body.contains("SubscriptionNotFound"));
    match answer {
        Err(error) if is_unseen(&error) => Err(error),
        answer => present(answer),
    }
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    match cause.downcast_ref::<Error>()?.kind() {
        ErrorKind::HttpResponse { status, raw_response, .. } =>
            Some(Answer { status: reqwest::StatusCode::from_u16(u16::from(*status)).ok(), after: http::retry_after(|name| raw_response.as_ref()?.headers().get_optional_str(&name.into())), .. }),
        ErrorKind::Credential => Some(Answer::unissued(true)),
        ErrorKind::Connection => Some(Answer::unissued(false)),
        _ => None,
    }
}

fn cloud(authority: &str) -> Result<CloudConfiguration, ProviderError> {
    match authority.trim_start_matches("https://").trim_end_matches('/') {
        "login.microsoftonline.com" => Ok(CloudConfiguration::AzurePublic),
        "login.microsoftonline.us" => Ok(CloudConfiguration::AzureGovernment),
        "login.chinacloudapi.cn" | "login.partner.microsoftonline.cn" => Ok(CloudConfiguration::AzureChina),
        host => Err(PROVIDER.refuse(host, "it names no known Azure authority host")),
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use resources::{
    COMPUTE_API, DISK_API, DeleteOption, InterfaceAddress, InterfaceSettings, NETWORK_API, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, PUBLIC_ADDRESSES, Reference, Resource, ResourceId,
    ResourceType, Revision, Sku, Subscription, VIRTUAL_MACHINES, failure,
};
