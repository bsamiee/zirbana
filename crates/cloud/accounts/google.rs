use core::error;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{Stream, stream};
use google_cloud_auth::credentials::{AccessTokenCredentials, Credentials};
use google_cloud_gax::error::rpc::{Code, StatusDetails};
use google_cloud_gax::error::{CredentialsError, Error};
use google_cloud_gax::{client_builder::ClientBuilder, client_builder::internal::ClientFactory};
use google_cloud_gax::{paginator::ItemPaginator, paginator::internal::PageableResponse};
use reqwest::StatusCode;
#[cfg(feature = "google-secrets")]
use reqwest::Url;
#[cfg(feature = "google-secrets")]
use secrecy::SecretSlice;
use uuid::Uuid;

use self::credentials::{Principal, ambient_account, bearer};
use self::retries::{ReachabilityRetry, ReachabilityThrottler};
use crate::errors::{Answer, ProviderError, causes, present};
use crate::http::{Cache, reachability, retry_after};
use crate::{provider::Provider, resource::Location, supplier::Scope};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "google-compute")]
pub mod compute_engine;
mod credentials;
#[cfg(feature = "google-quotas")]
mod quotas;
mod retries;

cfg_select! {
    any(feature = "google-compute", feature = "google-filestore", feature = "google-sql") => {
        mod mutations;
        mod operations;

        pub use mutations::Mutation;
        pub use operations::Service;
    }
    feature = "google-dns" => {
        mod operations;

        pub use operations::Service;
    }
    _ => {}
}

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const HOST: &str = "googleapis.com";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    credentials: AccessTokenCredentials,
    principal: Principal,
    credential_key: Arc<str>,
    pub cache: Cache,
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let (credentials, principal) = credential.connect()?;
        Ok(Self { credentials, principal, credential_key: Uuid::new_v4().to_string().into(), cache: Cache::default() })
    }

    pub async fn token(&self) -> Result<String, ProviderError> { bearer(&self.credentials).await }

    #[must_use]
    pub fn credentials(&self) -> Credentials { self.credentials.clone().into() }

    #[cfg(feature = "google-secrets")]
    pub async fn secret(&self, name: &str, version: Option<&str>, endpoint: Option<&Url>) -> Result<Option<crate::SecretVersion<SecretSlice<u8>>>, ProviderError> {
        let client = self.open_at(endpoint.map(Url::as_str), google_cloud_secretmanager_v1::client::SecretManagerService::builder()).await?;
        let name = format!("{name}/versions/{}", version.unwrap_or("latest"));
        let request = client.access_secret_version().set_name(&name);
        optional(request.send().await, "read a Secret Manager version")?
            .map(|answer| {
                answer
                    .payload
                    .map(|payload| crate::SecretVersion { value: SecretSlice::from(Vec::from(payload.data)), version: Some(answer.name).filter(|resource| !resource.is_empty()) })
                    .ok_or_else(|| ProviderError::Unusable { provider: PROVIDER, defect: "no secret value", resource: name })
            })
            .transpose()
    }

    pub async fn account(&self) -> Result<Option<String>, ProviderError> {
        match &self.principal {
            Principal::Ambient => self.cache.get("account", ambient_account).await,
            Principal::Configured(email) => Ok(email.clone()),
        }
    }

    pub async fn open<F, T>(&self, builder: ClientBuilder<F, Credentials>) -> Result<T, ProviderError>
    where
        F: ClientFactory<Client = T, Credentials = Credentials>,
        T: Clone + Send + Sync + 'static,
    {
        self.open_at(None, builder).await
    }

    async fn open_at<F, T>(&self, endpoint: Option<&str>, builder: ClientBuilder<F, Credentials>) -> Result<T, ProviderError>
    where
        F: ClientFactory<Client = T, Credentials = Credentials>,
        T: Clone + Send + Sync + 'static,
    {
        let host = Arc::<str>::from(endpoint.unwrap_or(HOST));
        [&host, &self.credential_key].into_iter().filter_map(|name| reachability(name)).collect::<Result<(), _>>()?;
        let builder = endpoint.into_iter().fold(builder.with_credentials(self.credentials()), ClientBuilder::with_endpoint);
        let retries = ReachabilityRetry::new(Arc::clone(&host), Arc::clone(&self.credential_key));
        let builder = builder.with_retry_policy(retries).with_retry_throttler(ReachabilityThrottler::new(Arc::clone(&host)));
        self.cache.get(&host, async || builder.build().await.map_err(ProviderError::sdk(PROVIDER, "open a Google Cloud client"))).await
    }
}

#[derive(Debug, Clone)]
pub struct Project {
    pub client: Client,
    pub id: String,
    pub location: Location,
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }

    #[cfg(any(feature = "google-compute", feature = "google-dns", feature = "google-filestore", feature = "google-sql"))]
    async fn progress(&self, receipt: &crate::operations::OperationReceipt) -> Result<crate::operations::Progress, ProviderError> {
        let (project, service, name) = receipt.decode::<(String, Service, String)>(PROVIDER)?;
        service.progress(&self.client, project, &name).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn optional<T>(answer: Result<T, Error>, operation: &'static str) -> Result<Option<T>, ProviderError> { present(answer.map_err(ProviderError::sdk(PROVIDER, operation))) }

pub fn items<Page>(pages: impl ItemPaginator<Page, Error>) -> impl Stream<Item = Result<Page::PageItem, Error>> + Send
where Page: PageableResponse {
    stream::unfold(pages, async |mut held| held.next().await.map(|item| (item, held)))
}

pub fn write_error(operation: &'static str) -> impl Fn(Error) -> ProviderError {
    move |source| match (source.is_timeout(), ProviderError::sdk(PROVIDER, operation)(source)) {
        (true, failure) => failure.unconfirmed(),
        (false, failure) => failure.mutation(),
    }
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let issue = |failure: &CredentialsError| Answer::unissued(!failure.is_transient());
    let call = |failure: &Error| Answer {
        status: status(failure),
        after: retry_after(|name| failure.http_headers()?.get(name)?.to_str().ok()),
        is_unsent: failure.is_binding() || failure.is_serialization() || failure.is_connect(),
    };
    cause.downcast_ref().map(issue).or_else(|| cause.downcast_ref().filter(|failure: &&Error| !failure.is_exhausted() && !failure.is_authentication()).map(call))
}

fn status(failure: &Error) -> Option<StatusCode> {
    let is_limit = |reason: &str| matches!(reason, "rateLimitExceeded" | "userRateLimitExceeded" | "RATE_LIMIT_EXCEEDED" | "CONCURRENT_OPERATIONS_QUOTA_EXCEEDED");
    let throttled = reasons(failure).any(is_limit).then_some(StatusCode::TOO_MANY_REQUESTS);
    throttled.or_else(|| failure.http_status_code().and_then(|status| StatusCode::from_u16(status).ok())).or_else(|| match failure.status()?.code {
        Code::InvalidArgument | Code::OutOfRange => Some(StatusCode::BAD_REQUEST),
        Code::Unauthenticated => Some(StatusCode::UNAUTHORIZED),
        Code::PermissionDenied => Some(StatusCode::FORBIDDEN),
        Code::NotFound => Some(StatusCode::NOT_FOUND),
        Code::AlreadyExists | Code::Aborted => Some(StatusCode::CONFLICT),
        Code::FailedPrecondition => Some(StatusCode::PRECONDITION_FAILED),
        Code::ResourceExhausted => Some(StatusCode::TOO_MANY_REQUESTS),
        Code::DeadlineExceeded => Some(StatusCode::GATEWAY_TIMEOUT),
        Code::Unavailable => Some(StatusCode::SERVICE_UNAVAILABLE),
        _ => None,
    })
}

fn reasons<'error>(failure: &'error (dyn error::Error + 'static)) -> impl Iterator<Item = &'error str> {
    let details = causes(failure).filter_map(<dyn error::Error>::downcast_ref::<Error>).filter_map(Error::status).flat_map(|status| &status.details);
    details.filter_map(|detail| if let StatusDetails::ErrorInfo(info) = detail { Some(info.reason.as_str()) } else { None })
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use credentials::Credential;
#[cfg(feature = "google-quotas")]
pub use quotas::applicable_limit;
