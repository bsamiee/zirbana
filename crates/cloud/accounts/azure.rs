use core::error;
use std::sync::Arc;

use azure_core::credentials::TokenCredential;
use azure_core::error::{Error, ErrorKind, ErrorResponse};
use azure_core::{cloud::resource_manager::CloudConfigurationExt, http::ClientOptions, http::poller::PollerStatus};
use futures::stream::BoxStream;
use reqwest::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use reqwest::{Method, StatusCode, Url};
#[cfg(feature = "azure-key-vault")]
use secrecy::SecretString;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, value::RawValue};
use uuid::Uuid;

use self::credentials::sign_in;
use crate::errors::{Answer, ProviderError, Refusal, Status, present};
use crate::http::{self, Protocol, Response, parse};
use crate::operations::{Operation, Progress, gone};
use crate::provider::{self, Provider};

// --- [MODULES] -------------------------------------------------------------------------

mod credentials;
#[expect(clippy::same_name_method, reason = "serde gives the functions of a `remote` type the names of its traits' methods")]
mod resources;

// --- [VALUES] --------------------------------------------------------------------------

pub const PROVIDER: Provider = Provider::Azure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Client {
    #[deref]
    api: http::Client,
    credential: Arc<dyn TokenCredential>,
    storage_domain: Arc<str>,
    pub login: Result<provider::Login, Refusal>,
}

impl Client {
    pub fn connect(credential: Credential<'_>, authority_host: Option<&str>) -> Result<Self, ProviderError> {
        let is_ambient = matches!(credential, Credential::Environment);
        let login = is_ambient.then_some(provider::Login::Machine).ok_or(Refusal::Unsupported("its login is one of Microsoft Entra ID. Give the machine a managed identity, and supply no credential"));
        let cloud = credential.cloud(authority_host)?;
        let endpoint = Url::parse(cloud.endpoint().unwrap_or_default()).map_err(ProviderError::sdk(PROVIDER, "address Azure Resource Manager"))?;
        let scope = cloud.default_scope().map_err(ProviderError::sdk(PROVIDER, "select the token scope"))?.into_owned();
        let audience = cloud.audience().map_err(ProviderError::sdk(PROVIDER, "read the domains of the cloud"))?;
        let storage_domain = audience.trim_start_matches("https://management.").trim_end_matches('/').into();
        let credential = credential.connect(ClientOptions { cloud: Some(Arc::new(cloud)), ..ClientOptions::default() }).map_err(ProviderError::sdk(PROVIDER, "build the credential"))?;
        let issuer = Arc::clone(&credential);
        let api = http::Client::new(PROVIDER, http::client()?, endpoint)?.with_protocol(Protocol { open, .. }).issued(move || sign_in(Arc::clone(&issuer), scope.clone()), None);
        Ok(Self { api, credential, storage_domain, login })
    }

    pub async fn token(&self, scope: &str) -> Result<String, ProviderError> {
        self.credential.get_token(&[scope], None).await.map(|issued| issued.token.secret().to_owned()).map_err(ProviderError::sdk(PROVIDER, "issue an access token"))
    }

    pub fn credential(&self) -> Arc<dyn TokenCredential> { Arc::clone(&self.credential) }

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
                crate::SecretVersion::of(PROVIDER, name, secret.value.map(SecretString::from), secret.id)
            })
            .transpose()
    }

    // --- [QUERIES]

    async fn read(&self, link: &str) -> Result<Response, ProviderError> { self.api.send(self.api.to(Method::GET, link)?).await }

    pub async fn find<T: DeserializeOwned>(&self, url: &Url) -> Result<Option<T>, ProviderError> { present(self.read(url.as_str()).await.and_then(|answer| answer.decode())) }

    pub async fn resource<P: DeserializeOwned>(&self, url: &Url) -> Result<Option<Resource<P>>, ProviderError> {
        let Some(response) = present(self.read(url.as_str()).await)? else { return Ok(None) };
        let header = response.headers.get(ETAG).and_then(|etag| etag.to_str().ok()).map(str::to_owned);
        response.decode::<Resource<P>>().map(|found| Some(Resource { etag: found.etag.or(header), ..found }))
    }

    pub async fn query(&self, link: &str, body: &impl Serialize) -> Result<Response, ProviderError> { self.api.query(self.api.to(Method::POST, link)?.json(body)).await }

    pub fn rows<T: DeserializeOwned + Send + 'static>(&self, first: Url) -> BoxStream<'_, Result<T, ProviderError>> { self.api.follow(first) }

    // --- [CHANGES]

    pub async fn change(&self, method: Method, url: &Url, revision: Option<Revision<'_>>, attempt: Uuid, body: Option<&(impl Serialize + Sync)>) -> Result<Operation, ProviderError> {
        let request = self.api.to(method.clone(), url.as_str())?.header("x-ms-client-request-id", attempt.to_string());
        let condition = revision.map(|revision| match revision {
            Revision::New => (IF_NONE_MATCH, "*"),
            Revision::Match(etag) => (IF_MATCH, etag),
        });
        let request = condition.into_iter().fold(request, |request, (header, etag)| request.header(header, etag));
        let changed = self.api.change(request, body).await.map(|answer| answer.operation);
        if method == Method::DELETE { gone(changed) } else { changed }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn location_name(region: &str) -> String { region.chars().filter(|character| *character != ' ').map(|character| character.to_ascii_lowercase()).collect() }

fn refusal(answer: &Response) -> Answer {
    let code = parse::<ErrorResponse>(&answer.body).ok().and_then(|refusal| refusal.error?.code);
    let status = match code.as_deref() {
        Some("SubscriptionNotFound") => Status::Forbidden,
        Some("AnotherOperationInProgress" | "ServerIsBusy") => Status::Locked,
        _ => answer.status.into(),
    };
    Answer { status, ..answer.answer() }
}

fn open(answer: Response) -> Result<Response, ProviderError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Page<'body> {
        #[serde(borrow)]
        value: &'body RawValue,
        next_link: Option<String>,
    }
    let answer = answer.accepted_or(refusal)?;
    let operation = started(&answer)?;
    Ok(match answer.decode() {
        Ok(Page { value, next_link }) if value.get().starts_with('[') => Response { body: answer.body.slice_ref(value.get().as_bytes()), next: next_link, operation, ..answer },
        Ok(_) | Err(_) => Response { operation, ..answer },
    })
}

// --- [PROGRESS]

fn started(response: &Response) -> Result<Operation, ProviderError> {
    let (request, method) = (&response.call.endpoint, &response.call.method);
    let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
    let link = ["azure-asyncoperation", "operation-location", "location"].into_iter().find_map(|name| response.headers.get(name)?.to_str().ok().map(str::trim).filter(|link| !link.is_empty()));
    let is_placed = matches!(*method, Method::PUT | Method::PATCH);
    match link {
        _ if *method == Method::GET => Ok(Operation::default()),
        Some(link) => {
            let mut monitor = request.join(link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
            if let (None, Some(version)) = (version(&monitor), version(request)) {
                monitor.query_pairs_mut().append_pair("api-version", &version);
            }
            Ok(Operation::new(monitor.as_str()))
        }
        None if is_placed && matches!(progress(response)?, Progress::Pending { .. }) => Ok(Operation::new(request.as_str())),
        None if !is_placed && response.status == StatusCode::ACCEPTED => Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        None => Ok(Operation::default()),
    }
}

fn progress(response: &Response) -> Result<Progress, ProviderError> {
    let report = if response.body.is_empty() { Value::Null } else { response.decode()? };
    let state = report.get("status").and_then(Value::as_str).map(PollerStatus::from).or_else(|| provisioning(&report));
    Ok(match state {
        Some(ended @ (PollerStatus::Failed | PollerStatus::Canceled)) => Progress::Failed { reason: format!("it ended as {ended:?}: {}", report.get("error").unwrap_or(&Value::Null)) },
        Some(PollerStatus::InProgress | PollerStatus::UnknownValue(_)) => Progress::Pending { after: response.retry_after() },
        None if response.status == StatusCode::ACCEPTED => Progress::Pending { after: response.retry_after() },
        Some(PollerStatus::Succeeded) | None => Progress::Finished,
    })
}

fn provisioning(resource: &Value) -> Option<PollerStatus> { resource.pointer("/properties/provisioningState")?.as_str().map(PollerStatus::from) }

// --- [ANSWERS]

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    match cause.downcast_ref::<Error>()?.kind() {
        ErrorKind::HttpResponse { status, raw_response, .. } => {
            let after = http::retry_after(|name| raw_response.as_ref()?.headers().get_optional_str(&name.into()));
            Some(Answer { status: StatusCode::from_u16(u16::from(*status)).ok()?.into(), after, .. })
        }
        ErrorKind::Credential => Some(Status::Unauthenticated.into()),
        ErrorKind::Connection => Some(Status::Unsent.into()),
        _ => None,
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use credentials::Credential;
pub use resources::{
    DeleteOption, InterfaceAddress, InterfaceSettings, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, PUBLIC_ADDRESSES, PublicAddress, Reference, Resource, ResourceId, ResourceIndex,
    ResourceType, Revision, Sku, Subscription, VIRTUAL_MACHINES,
};
