use core::error;
use std::sync::Arc;

use azure_core::credentials::TokenCredential;
use azure_core::error::{Error, ErrorKind, ErrorResponse};
use azure_core::{cloud::resource_manager::CloudConfigurationExt, http::ClientOptions, http::poller::PollerStatus};
use futures::stream::BoxStream;
use reqwest::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use reqwest::{Method, RequestBuilder, StatusCode, Url};
#[cfg(feature = "azure-key-vault")]
use secrecy::SecretString;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json, value::RawValue};
use uuid::Uuid;

use self::credentials::Login;
use crate::errors::{Answer, ProviderError, Refusal, present};
use crate::http::{self, Protocol, Response, omit_nulls, parse};
use crate::operations::{Operation, Progress, gone};
use crate::provider::{self, Provider};

// --- [MODULES] -------------------------------------------------------------------------

mod credentials;
#[expect(clippy::same_name_method, reason = "serde gives the functions of a `remote` type the names of its traits' methods")]
mod resources;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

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
        let api = http::Client::new(PROVIDER, http::client()?, endpoint)?
            .with_protocol(Protocol { open, is_contended: Some(is_contended), .. })
            .issued(Arc::new(Login { credential: Arc::clone(&credential), scope }));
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
        let stated = body.map(|body| omit_nulls(json!(body)));
        let changed = self.api.send(stated.iter().fold(request, RequestBuilder::json)).await.map(|answer| answer.operation);
        if method == Method::DELETE { gone(changed) } else { changed }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn location_name(region: &str) -> String { region.chars().filter(|character| *character != ' ').map(|character| character.to_ascii_lowercase()).collect() }

fn code(body: &[u8]) -> Option<String> { parse::<ErrorResponse>(body).ok()?.error?.code }

fn is_contended(error: &ProviderError) -> bool {
    let ProviderError::Answered { body, .. } = error else { return false };
    matches!(code(body.as_bytes()).as_deref(), Some("AnotherOperationInProgress" | "ServerIsBusy"))
}

fn open(answer: Response) -> Result<Response, ProviderError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Page<'body> {
        #[serde(borrow)]
        value: &'body RawValue,
        next_link: Option<String>,
    }
    let is_out_of_reach = answer.status == StatusCode::NOT_FOUND && code(&answer.body).as_deref() == Some("SubscriptionNotFound");
    let answer = Response { status: if is_out_of_reach { StatusCode::FORBIDDEN } else { answer.status }, ..answer }.accepted()?;
    let operation = started(&answer)?;
    Ok(match answer.decode() {
        Ok(Page { value, next_link }) if value.get().starts_with('[') => Response { body: answer.body.slice_ref(value.get().as_bytes()), next: next_link, operation, ..answer },
        Ok(_) | Err(_) => Response { operation, ..answer },
    })
}

// --- [PROGRESS]

fn started(response: &Response) -> Result<Operation, ProviderError> {
    let request = &response.call.endpoint;
    let version = |address: &Url| address.query_pairs().find_map(|(name, version)| name.eq_ignore_ascii_case("api-version").then(|| version.into_owned()));
    let link = ["azure-asyncoperation", "operation-location", "location"].into_iter().find_map(|name| response.headers.get(name)?.to_str().ok().map(str::trim).filter(|link| !link.is_empty()));
    let address = match (link, &response.call.method, response.status) {
        (_, &Method::GET, _) => None,
        (Some(link), ..) => {
            let mut monitor = request.join(link).map_err(ProviderError::sdk(PROVIDER, "address the Azure operation"))?;
            if let (None, Some(version)) = (version(&monitor), version(request)) {
                monitor.query_pairs_mut().append_pair("api-version", &version);
            }
            Some(monitor)
        }
        (None, &Method::PUT | &Method::PATCH, StatusCode::ACCEPTED) => Some(request.clone()),
        (None, &Method::PUT | &Method::PATCH, _) => state(&report(response)?).as_ref().is_some_and(is_pending).then(|| request.clone()),
        (None, _, StatusCode::ACCEPTED) => return Err(ProviderError::sdk(PROVIDER, "read the Azure operation")(format!("{request} named no operation to follow"))),
        (None, ..) => None,
    };
    Ok(address.map_or_default(|url| Operation::new(url.as_str())))
}

fn progress(response: &Response) -> Result<Progress, ProviderError> {
    let report = report(response)?;
    Ok(match state(&report) {
        Some(state @ (PollerStatus::Failed | PollerStatus::Canceled)) => Progress::Failed { reason: format!("it ended as {state:?}: {}", report.get("error").unwrap_or(&Value::Null)) },
        state if state.as_ref().map_or(response.status == StatusCode::ACCEPTED, is_pending) => Progress::Pending { after: response.retry_after() },
        _ => Progress::Finished,
    })
}

fn report(response: &Response) -> Result<Value, ProviderError> {
    if response.body.is_empty() { Ok(Value::Null) } else { parse(&response.body).map_err(ProviderError::sdk(PROVIDER, "decode the Azure operation")) }
}

fn state(report: &Value) -> Option<PollerStatus> { report.get("status").and_then(Value::as_str).map(PollerStatus::from).or_else(|| provisioning(report)) }

fn provisioning(resource: &Value) -> Option<PollerStatus> { resource.pointer("/properties/provisioningState")?.as_str().map(PollerStatus::from) }

const fn is_pending(status: &PollerStatus) -> bool { matches!(status, PollerStatus::InProgress | PollerStatus::UnknownValue(_)) }

// --- [ANSWERS]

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
pub use resources::{
    COMPUTE_API, DeleteOption, InterfaceAddress, InterfaceSettings, NETWORK_API, NETWORK_INTERFACES, NetworkInterface, NetworkProfile, PUBLIC_ADDRESSES, PublicAddress, Reference, Resource,
    ResourceId, ResourceIndex, ResourceType, Revision, Sku, Subscription, VIRTUAL_MACHINES,
};
