use core::{error, time::Duration};
use std::sync::Arc;

use async_trait::async_trait;
use futures::{Stream, TryStreamExt, stream};
use google_cloud_auth::credentials::{AccessTokenCredentials, Credentials};
use google_cloud_gax::error::rpc::{self, Code, StatusDetails};
use google_cloud_gax::error::{CredentialsError, Error};
#[cfg(feature = "google-compute")]
use google_cloud_gax::paginator::Paginator;
use google_cloud_gax::{client_builder::ClientBuilder, client_builder::internal::ClientFactory};
use google_cloud_gax::{paginator::ItemPaginator, paginator::internal::PageableResponse};
use google_cloud_gax::{retry_policy::RetryPolicyExt, retry_throttler::AdaptiveThrottler};
use reqwest::StatusCode;
#[cfg(feature = "google-secrets")]
use reqwest::Url;
#[cfg(feature = "google-secrets")]
use secrecy::SecretSlice;

use self::credentials::{Principal, ambient_account, bearer};
use self::retries::{ReachabilityRetry, ReachabilityThrottler};
use crate::errors::{Answer, ProviderError, Refusal, Status, completion, present};
use crate::http::{Cache, reachability, retry_after};
use crate::provider::{Login, Provider};
use crate::{resource::Location, supplier::Scope};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "google-compute")]
pub mod compute_engine;
mod credentials;
#[cfg(any(feature = "google-compute", feature = "google-filestore", feature = "google-sql"))]
mod mutations;
#[cfg(any(feature = "google-compute", feature = "google-dns", feature = "google-filestore", feature = "google-sql"))]
mod operations;
#[cfg(feature = "google-quotas")]
mod quotas;
mod retries;

// --- [VALUES] --------------------------------------------------------------------------

pub const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Client {
    credentials: AccessTokenCredentials,
    principal: Principal,
    credential_key: Arc<str>,
    pub login: Result<Login, Refusal>,
    pub cache: Cache,
}

impl Client {
    pub fn credentials(&self) -> Credentials { self.credentials.clone().into() }
    pub async fn token(&self) -> Result<String, ProviderError> { bearer(&self.credentials).await }

    #[cfg(feature = "google-secrets")]
    pub async fn secret(&self, name: &str, version: Option<&str>, endpoint: Option<&Url>) -> Result<crate::SecretVersion<SecretSlice<u8>>, ProviderError> {
        let client = self.open_at(endpoint.map(Url::as_str), google_cloud_secretmanager_v1::client::SecretManagerService::builder()).await?;
        let name = format!("{name}/versions/{}", version.unwrap_or("latest"));
        let found = client.access_secret_version().set_name(&name).send().await.map_err(ProviderError::sdk(PROVIDER, "read a Secret Manager version"))?;
        let value = found.payload.map(|payload| SecretSlice::from(Vec::from(payload.data)));
        crate::SecretVersion::of(PROVIDER, &name, value, Some(found.name).filter(|resource| !resource.is_empty()))
    }

    pub async fn account(&self) -> Result<Option<String>, ProviderError> {
        match &self.principal {
            Principal::Ambient => self.cache.get("account", ambient_account).await,
            Principal::Configured(email) => Ok(email.clone()),
        }
    }

    pub async fn open<F: ClientFactory<Client: Clone + Send + Sync + 'static, Credentials = Credentials>>(&self, builder: ClientBuilder<F, Credentials>) -> Result<F::Client, ProviderError> {
        self.open_at(None, builder).await
    }

    async fn open_at<F>(&self, endpoint: Option<&str>, builder: ClientBuilder<F, Credentials>) -> Result<F::Client, ProviderError>
    where F: ClientFactory<Client: Clone + Send + Sync + 'static, Credentials = Credentials> {
        let host = Arc::<str>::from(endpoint.unwrap_or("googleapis.com"));
        [&host, &self.credential_key].into_iter().filter_map(|name| reachability(name)).collect::<Result<(), _>>()?;
        let builder = endpoint.into_iter().fold(builder.with_credentials(self.credentials()), ClientBuilder::with_endpoint);
        let retries = ReachabilityRetry { host: Arc::clone(&host), credential_key: Arc::clone(&self.credential_key) }.with_time_limit(Duration::from_mins(2));
        let builder = builder.with_retry_policy(retries).with_retry_throttler(ReachabilityThrottler { host: Arc::clone(&host), throttler: AdaptiveThrottler::default() });
        self.cache.get(&host, async || builder.build().await.map_err(ProviderError::sdk(PROVIDER, "open a Google Cloud client"))).await
    }
}

#[derive(Debug, Clone)]
pub struct Project {
    pub mut(self) client: Client,
    pub mut(self) id: String,
    pub mut(self) location: Location,
}

impl Project {
    pub fn new(client: Client, id: &str, location: Location) -> Self { Self { client, id: id.to_owned(), location: located(location) } }

    pub fn zone(&self) -> Result<&str, ProviderError> { self.location.zone.as_deref().ok_or_else(|| PROVIDER.refuse("the request", "it needs a zone")) }
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { PROVIDER }
    fn location(&self) -> &Location { &self.location }
    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }

    #[cfg(any(feature = "google-compute", feature = "google-dns", feature = "google-filestore", feature = "google-sql"))]
    async fn progress(&self, receipt: &serde_json::Value) -> Result<crate::operations::Progress, ProviderError> {
        let (project, service, name) = PROVIDER.decode::<(String, Service, String)>(receipt)?;
        service.progress(&self.client, project, &name).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn located(location: Location) -> Location {
    let region = || Some(location.zone.as_deref()?.rsplit_once('-')?.0.to_owned());
    Location { region: location.region.or_else(region), ..location }
}

pub fn optional<T>(answer: Result<T, Error>, operation: &'static str) -> Result<Option<T>, ProviderError> { present(answer.map_err(ProviderError::sdk(PROVIDER, operation))) }

pub fn items<Page: PageableResponse>(pages: impl ItemPaginator<Page, Error>) -> impl Stream<Item = Result<Page::PageItem, ProviderError>> + Send {
    stream::unfold(pages, async |mut held| held.next().await.map(|item| (item, held))).map_err(ProviderError::sdk(PROVIDER, completion::<Page>("Response")))
}

pub fn write_error(operation: &'static str) -> impl Fn(Error) -> ProviderError {
    move |source| match (source.is_timeout(), ProviderError::sdk(PROVIDER, operation)(source)) {
        (true, failure) => failure.unconfirmed(),
        (false, failure) => failure.mutation(),
    }
}

#[cfg(feature = "google-compute")]
pub(crate) fn pages<Page: PageableResponse + Send>(pages: impl Paginator<Page, Error>) -> impl Stream<Item = Result<Page, ProviderError>> + Send {
    stream::unfold(pages, async |mut held| held.next().await.map(|page| (page, held))).map_err(ProviderError::sdk(PROVIDER, completion::<Page>("Response")))
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let issued = |failure: &CredentialsError| if failure.is_transient() { Status::Unsent } else { Status::Unauthenticated };
    let called = |failure: &Error| Some(Answer { status: status(failure)?, after: retry_after(|name| failure.http_headers()?.get(name)?.to_str().ok()), .. });
    cause.downcast_ref().map(issued).map(Answer::from).or_else(|| cause.downcast_ref().and_then(called))
}

fn status(failure: &Error) -> Option<Status> {
    match failure {
        failure if failure.is_binding() || failure.is_serialization() => Some(Status::Invalid),
        failure if failure.is_connect() => Some(Status::Unsent),
        failure if failure.is_timeout() => Some(Status::TimedOut),
        failure if failure.is_deserialization() => Some(Status::Unreadable),
        failure => {
            let answered = || Some(StatusCode::from_u16(failure.http_status_code()?).ok()?.into());
            failure.status().and_then(refusal).or_else(answered).or_else(|| failure.status().map(|status| coded(status.code)))
        }
    }
}

fn refusal(status: &rpc::Status) -> Option<Status> {
    let mut reasons = status.details.iter().filter_map(|detail| if let StatusDetails::ErrorInfo(info) = detail { Some(info.reason.as_str()) } else { None });
    let named = reasons.find_map(|reason| match reason {
        "rateLimitExceeded" | "userRateLimitExceeded" | "RATE_LIMIT_EXCEEDED" | "CONCURRENT_OPERATIONS_QUOTA_EXCEEDED" => Some(Status::Throttled),
        "operationInProgress" | "resourceNotReady" => Some(Status::Locked),
        _ => None,
    });
    named.or_else(|| status.message.contains("There is a peering operation in progress").then_some(Status::Locked))
}

const fn coded(code: Code) -> Status {
    match code {
        Code::InvalidArgument | Code::OutOfRange => Status::Invalid,
        Code::Unauthenticated => Status::Unauthenticated,
        Code::PermissionDenied => Status::Forbidden,
        Code::NotFound => Status::Absent,
        Code::AlreadyExists | Code::Aborted => Status::Conflict,
        Code::FailedPrecondition => Status::Changed,
        Code::ResourceExhausted => Status::Throttled,
        Code::Unimplemented => Status::Unsupported,
        Code::DeadlineExceeded => Status::TimedOut,
        _ => Status::Unknown,
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use credentials::Credential;
#[cfg(any(feature = "google-compute", feature = "google-filestore", feature = "google-sql"))]
pub use mutations::Mutation;
#[cfg(any(feature = "google-compute", feature = "google-dns", feature = "google-filestore", feature = "google-sql"))]
pub use operations::Service;
#[cfg(feature = "google-quotas")]
pub use quotas::applicable_limit;
