use core::error;
use core::time::Duration;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{Stream, stream};
use google_cloud_auth::credentials::{self, CacheableResource, Credentials, external_account, service_account};
use google_cloud_gax::client_builder::ClientBuilder;
use google_cloud_gax::client_builder::internal::ClientFactory;
use google_cloud_gax::error::rpc::{Code, StatusDetails};
use google_cloud_gax::error::{CredentialsError, Error};
use google_cloud_gax::paginator::ItemPaginator;
use google_cloud_gax::paginator::internal::PageableResponse;
use google_cloud_gax::retry_policy::{Aip194Strict, LimitedElapsedTime, RetryPolicy, RetryPolicyExt};
use google_cloud_gax::retry_result::RetryResult;
use google_cloud_gax::retry_state::RetryState;
use google_cloud_gax::retry_throttler::{AdaptiveThrottler, RetryThrottler};
use google_cloud_gax::throttle_result::ThrottleResult;
use reqwest::StatusCode;
use reqwest::header::AUTHORIZATION;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::cache::Cache;
#[cfg(feature = "google-dns")]
use crate::cloud_dns;
#[cfg(feature = "google-sql")]
use crate::cloud_sql;
#[cfg(feature = "google-compute")]
use crate::compute_engine;
use crate::errors::{Answer, ProviderError, causes, is_unconnected, present};
use crate::http::{REPEATS, parse, retry_after};
use crate::provider::{Operation, Progress, Provider};
use crate::reach::{look, reached, unreached};
use crate::resource::Location;
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = "googleapis.com";

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

const EMAIL_SCOPE: &str = "https://www.googleapis.com/auth/userinfo.email";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Credential<'credential> {
    ServiceAccount(&'credential str),
    ExternalAccount(&'credential str),
    ApplicationDefault,
}

#[derive(Debug, Clone)]
enum Login {
    Ambient,
    Stated(Option<String>),
}

#[derive(Debug, Clone)]
pub struct Client {
    credentials: Credentials,
    login: Login,
    desk: Arc<str>,
    cache: Cache,
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let decode = |json: &str| parse(json.as_bytes()).map_err(ProviderError::sdk(Provider::Google, "decode credential"));
        let (built, login) = match credential {
            Credential::ServiceAccount(json) => {
                let key: Value = decode(json)?;
                let login = Login::Stated(key.get("client_email").and_then(Value::as_str).map(str::to_owned));
                (service_account::Builder::new(key).with_access_specifier(service_account::AccessSpecifier::from_scopes([SCOPE])).build(), login)
            }
            Credential::ExternalAccount(json) => {
                let source: Value = decode(json)?;
                let impersonated = source.get("service_account_impersonation_url").and_then(|url| url.as_str()?.rsplit_once("/serviceAccounts/")?.1.strip_suffix(":generateAccessToken"));
                let login = Login::Stated(impersonated.map(str::to_owned));
                (external_account::Builder::new(source).with_scopes([SCOPE]).build(), login)
            }
            Credential::ApplicationDefault => (credentials::Builder::default().with_scopes([SCOPE]).build(), Login::Ambient),
        };
        built.map(|credentials| Self { credentials, login, desk: Uuid::new_v4().to_string().into(), cache: Cache::default() }).map_err(ProviderError::sdk(Provider::Google, "build credential"))
    }

    pub async fn token(&self) -> Result<String, ProviderError> { bearer(&self.credentials).await }

    pub async fn account(&self) -> Result<Option<String>, ProviderError> {
        const NAME: &str = "name the signed-in account";
        let ambient = async || match credentials::Builder::default().with_scopes([SCOPE]).build_signer() {
            Err(unsigned) if unsigned.is_not_supported() => {
                let login = credentials::Builder::default().with_scopes([EMAIL_SCOPE]).build().map_err(ProviderError::sdk(Provider::Google, NAME))?;
                let client = crate::http::Client::hosted(Provider::Google, "https://openidconnect.googleapis.com/v1")?.authorized("Bearer", &bearer(&login).await?)?;
                let profile = client.get::<Value>(["userinfo"], &[]).await?;
                Ok(profile.get("email").and_then(Value::as_str).map(str::to_owned))
            }
            signer => signer.map_err(ProviderError::sdk(Provider::Google, NAME))?.client_email().await.map(Some).map_err(ProviderError::sdk(Provider::Google, NAME)),
        };
        match &self.login {
            Login::Ambient => self.cached("account", ambient).await,
            Login::Stated(account) => Ok(account.clone()),
        }
    }

    pub async fn open<F, T>(&self, builder: ClientBuilder<F, Credentials>) -> Result<T, ProviderError>
    where
        F: ClientFactory<Client = T, Credentials = Credentials>,
        T: Clone + Send + Sync + 'static,
    {
        [HOST, &self.desk].into_iter().filter_map(look).collect::<Result<(), _>>()?;
        let retries = Looking { desk: Arc::clone(&self.desk), policy: Unthrottled.with_time_limit(Duration::from_mins(2)) };
        let builder = builder.with_credentials(self.credentials.clone()).with_retry_policy(retries).with_retry_throttler(Answered(AdaptiveThrottler::default()));
        self.cached("", async || builder.build().await.map_err(ProviderError::sdk(Provider::Google, "open a Google Cloud client"))).await
    }

    pub async fn cached<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        self.cache.get(key, load).await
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

#[derive(Debug)]
struct Looking {
    desk: Arc<str>,
    policy: LimitedElapsedTime<Unthrottled>,
}

impl RetryPolicy for Looking {
    fn on_error(&self, state: &RetryState, error: Error) -> RetryResult {
        let host = if error.is_authentication() { &*self.desk } else { HOST };
        let is_unsent = error.is_connect() || causes(&error).any(is_unconnected);
        let is_silent = || error.is_timeout() || causes(&error).filter_map(<dyn error::Error>::downcast_ref).any(reqwest::Error::is_request);
        let is_unanswered = is_unsent || state.idempotent && is_silent();
        if error.http_status_code().is_some() || error.status().is_some() {
            reached(host);
        }
        match (look(host), self.policy.on_error(state, error)) {
            (Some(Ok(())), flow) => flow,
            (_, flow) if !is_unanswered => flow,
            (None, RetryResult::Continue(error)) if usize::try_from(state.attempt_count).is_ok_and(|attempts| attempts <= REPEATS) => RetryResult::Continue(error),
            (_, RetryResult::Continue(error) | RetryResult::Exhausted(error) | RetryResult::Permanent(error)) => {
                let failure = unreached(Provider::Google, host, ProviderError::sdk(Provider::Google, "connect")(error));
                RetryResult::Permanent(if is_unsent { Error::connect(failure) } else { Error::timeout(failure) })
            }
        }
    }

    fn on_throttle(&self, state: &RetryState, error: Error) -> ThrottleResult { self.policy.on_throttle(state, error) }

    fn remaining_time(&self, state: &RetryState) -> Option<Duration> { self.policy.remaining_time(state) }
}

#[derive(Debug)]
struct Answered(AdaptiveThrottler);

impl RetryThrottler for Answered {
    fn throttle_retry_attempt(&self) -> bool { self.0.throttle_retry_attempt() }

    fn on_retry_failure(&mut self, flow: &RetryResult) { self.0.on_retry_failure(flow); }

    fn on_success(&mut self) {
        reached(HOST);
        self.0.on_success();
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

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        match operation.receipt::<(String, Service, String)>(Provider::Google)? {
            #[cfg(feature = "google-compute")]
            (project, Service::Compute(location), name) => compute_engine::progress(&self.client, &project, location, &name).await,
            #[cfg(feature = "google-dns")]
            (project, Service::Dns { zone }, name) => cloud_dns::progress(&self.client, &project, &zone, &name).await,
            #[cfg(feature = "google-sql")]
            (project, Service::Sql, name) => cloud_sql::progress(&self.client, &project, &name).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn bearer(credentials: &Credentials) -> Result<String, ProviderError> {
    const AUTHORIZE: &str = "issue an access token";
    let issued = credentials.headers(http::Extensions::new()).await.map_err(ProviderError::sdk(Provider::Google, AUTHORIZE))?;
    let bearer = if let CacheableResource::New { data, .. } = &issued { data.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer ")) } else { None };
    bearer.map(str::to_owned).ok_or_else(|| ProviderError::sdk(Provider::Google, AUTHORIZE)("the credential gave no bearer token"))
}

pub fn optional<T>(answer: Result<T, Error>, operation: &'static str) -> Result<Option<T>, ProviderError> { present(answer.map_err(ProviderError::sdk(Provider::Google, operation))) }

pub fn items<Page>(pages: impl ItemPaginator<Page, Error>) -> impl Stream<Item = Result<Page::PageItem, Error>> + Send
where Page: PageableResponse {
    stream::unfold(pages, async |mut held| held.next().await.map(|item| (item, held)))
}

pub fn write_error(operation: &'static str) -> impl Fn(Error) -> ProviderError {
    move |source| match (source.is_timeout(), ProviderError::sdk(Provider::Google, operation)(source)) {
        (true, failure) => failure.unconfirmed(),
        (false, failure) => failure.mutation(),
    }
}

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
    let is_limit = |reason: &str| matches!(reason, "rateLimitExceeded" | "userRateLimitExceeded" | "RATE_LIMIT_EXCEEDED" | "CONCURRENT_OPERATIONS_QUOTA_EXCEEDED");
    let is_throttled = |detail: &StatusDetails| matches!(detail, StatusDetails::ErrorInfo(info) if is_limit(&info.reason));
    let throttled = failure.status().filter(|status| status.details.iter().any(is_throttled)).map(|_| StatusCode::TOO_MANY_REQUESTS);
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
