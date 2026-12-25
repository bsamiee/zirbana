use core::error;
use core::time::Duration;

use async_trait::async_trait;
use futures::{Stream, stream};
use google_cloud_auth::credentials::{self, CacheableResource, Credentials, external_account, service_account};
use google_cloud_gax::client_builder::ClientBuilder;
use google_cloud_gax::client_builder::internal::ClientFactory;
use google_cloud_gax::error::rpc::{Code, StatusDetails};
use google_cloud_gax::error::{CredentialsError, Error};
use google_cloud_gax::paginator::ItemPaginator;
use google_cloud_gax::paginator::internal::PageableResponse;
use google_cloud_gax::retry_policy::{Aip194Strict, RetryPolicy, RetryPolicyExt};
use google_cloud_gax::retry_result::RetryResult;
use google_cloud_gax::retry_state::RetryState;
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use serde::{Deserialize, Serialize};

use crate::cache::Cache;
#[cfg(feature = "google-dns")]
use crate::cloud_dns;
#[cfg(feature = "google-sql")]
use crate::cloud_sql;
#[cfg(feature = "google-compute")]
use crate::compute_engine;
use crate::errors::{Answer, ProviderError, present};
use crate::http::{parse, retry_after};
use crate::provider::{Operation, Progress, Provider};
use crate::resource::Location;
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    ServiceAccount(&'credential str),
    ExternalAccount(&'credential str),
    ApplicationDefault,
}

#[derive(Debug, Clone)]
pub struct Client {
    credentials: Credentials,
    cache: Cache,
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let decode = |json: &str| parse(json.as_bytes()).map_err(ProviderError::sdk(Provider::Google, "decode credential"));
        match credential {
            Credential::ServiceAccount(json) => service_account::Builder::new(decode(json)?).with_access_specifier(service_account::AccessSpecifier::from_scopes([SCOPE])).build(),
            Credential::ExternalAccount(json) => external_account::Builder::new(decode(json)?).with_scopes([SCOPE]).build(),
            Credential::ApplicationDefault => credentials::Builder::default().with_scopes([SCOPE]).build(),
        }
        .map(|credentials| Self { credentials, cache: Cache::default() })
        .map_err(ProviderError::sdk(Provider::Google, "build credential"))
    }

    pub async fn token(&self) -> Result<String, ProviderError> {
        const AUTHORIZE: &str = "issue an access token";
        let issued = self.credentials.headers(http::Extensions::new()).await.map_err(ProviderError::sdk(Provider::Google, AUTHORIZE))?;
        let bearer = match &issued {
            CacheableResource::New { data, .. } => data.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer ")),
            CacheableResource::NotModified => None,
        };
        bearer.map(str::to_owned).ok_or_else(|| ProviderError::sdk(Provider::Google, AUTHORIZE)("the credential gave no bearer token"))
    }

    pub async fn open<F, T>(&self, builder: ClientBuilder<F, Credentials>) -> Result<T, ProviderError>
    where
        F: ClientFactory<Client = T, Credentials = Credentials>,
        T: Clone + Send + Sync + 'static,
    {
        let retries = Unthrottled.with_time_limit(Duration::from_mins(2));
        let open = async || builder.with_credentials(self.credentials.clone()).with_retry_policy(retries).build().await.map_err(ProviderError::sdk(Provider::Google, "open a Google Cloud client"));
        self.cached("", open).await
    }

    pub async fn cached<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        self.cache.get(Provider::Google, key, load).await
    }

    pub async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let (project, service, name) = operation.receipt::<(String, Service, String)>(Provider::Google)?;
        match service {
            #[cfg(feature = "google-compute")]
            Service::Compute(location) => compute_engine::progress(self, &project, location, &name).await,
            #[cfg(feature = "google-dns")]
            Service::Dns { zone } => cloud_dns::progress(self, &project, &zone, &name).await,
            #[cfg(feature = "google-sql")]
            Service::Sql => cloud_sql::progress(self, &project, &name).await,
            #[cfg(not(all(feature = "google-compute", feature = "google-dns", feature = "google-sql")))]
            Service::Other => {
                let refused = Provider::Google.refuse(format!("{name} in {project}"), "following it needs the feature of its service");
                core::future::ready(Err(refused)).await
            }
        }
    }
}

#[derive(Debug)]
struct Unthrottled;

impl RetryPolicy for Unthrottled {
    fn on_error(&self, state: &RetryState, error: Error) -> RetryResult {
        match status(&error) {
            Some(StatusCode::TOO_MANY_REQUESTS) => RetryResult::Continue(error),
            _ => Aip194Strict.on_error(state, error),
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Service {
    #[cfg(feature = "google-compute")]
    Compute(compute_engine::Location),
    #[cfg(feature = "google-dns")]
    Dns { zone: String },
    #[cfg(feature = "google-sql")]
    Sql,
    #[cfg(not(all(feature = "google-compute", feature = "google-dns", feature = "google-sql")))]
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone)]
pub struct Project {
    pub client: Client,
    pub id: String,
    pub location: Location,
}

#[async_trait]
impl Scope for Project {
    fn provider(&self) -> Provider { Provider::Google }

    fn location(&self) -> &Location { &self.location }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.id.clone())) }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> { self.client.status(operation).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn optional<T>(answer: Result<T, Error>, operation: &'static str) -> Result<Option<T>, ProviderError> { present(answer.map_err(ProviderError::sdk(Provider::Google, operation))) }

pub fn items<Page>(pages: impl ItemPaginator<Page, Error>) -> impl Stream<Item = Result<Page::PageItem, Error>> + Send
where Page: PageableResponse {
    stream::unfold(pages, async |mut held| held.next().await.map(|item| (item, held)))
}

pub fn write_error(operation: &'static str) -> impl Fn(Error) -> ProviderError { move |source| ProviderError::sdk(Provider::Google, operation)(source).mutation() }

#[cfg(any(feature = "google-compute", feature = "google-dns", feature = "google-sql"))]
pub(crate) fn submitted(project: &str, service: &Service, name: Option<String>) -> Result<Operation, ProviderError> {
    let missing = || ProviderError::sdk(Provider::Google, "follow the operation")("the answer omitted its name").unconfirmed();
    name.filter(|name| !name.is_empty()).map(|name| Operation::new(Provider::Google, serde_json::json!((project, service, name)))).ok_or_else(missing)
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
    let reasons = failure.status().into_iter().flat_map(|status| &status.details).filter_map(|detail| if let StatusDetails::ErrorInfo(info) = detail { Some(info.reason.as_str()) } else { None });
    let throttled = reasons.filter(|reason| matches!(*reason, "rateLimitExceeded" | "userRateLimitExceeded" | "RATE_LIMIT_EXCEEDED" | "CONCURRENT_OPERATIONS_QUOTA_EXCEEDED")).map(|_| StatusCode::TOO_MANY_REQUESTS).next();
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
