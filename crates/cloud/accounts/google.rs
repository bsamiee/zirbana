use core::{error, time::Duration};
use std::sync::Arc;

use async_trait::async_trait;
use futures::{Stream, stream};
use google_cloud_auth::credentials::{self, AccessToken, AccessTokenCredentials, AccessTokenCredentialsProvider, CacheableResource, Credentials, CredentialsProvider};
use google_cloud_auth::{build_errors, credentials::external_account, credentials::service_account};
use google_cloud_gax::error::rpc::{Code, StatusDetails};
use google_cloud_gax::error::{CredentialsError, Error};
use google_cloud_gax::retry_policy::{Aip194Strict, LimitedElapsedTime, RetryPolicy, RetryPolicyExt};
use google_cloud_gax::retry_throttler::{AdaptiveThrottler, RetryThrottler};
use google_cloud_gax::throttle_result::ThrottleResult;
use google_cloud_gax::{client_builder::ClientBuilder, client_builder::internal::ClientFactory};
use google_cloud_gax::{paginator::ItemPaginator, paginator::internal::PageableResponse};
use google_cloud_gax::{retry_result::RetryResult, retry_state::RetryState};
use http::{Extensions, HeaderMap};
use reqwest::{StatusCode, Url};
#[cfg(feature = "google-secrets")]
use secrecy::SecretSlice;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

#[cfg(feature = "google-compute")]
use crate::compute_engine;
use crate::errors::{Answer, ProviderError, causes, is_unconnected, present};
use crate::http::{REPEATS, parse, reachability, record_reachable, record_unreachable, retry_after};
use crate::provider::{Operation, OperationReceipt, Progress, Provider};
use crate::resource::Location;
use crate::supplier::{Cache, Scope};

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = "googleapis.com";

const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug, Clone, Copy)]
pub enum Credential<'credential> {
    ServiceAccount(#[debug(skip)] &'credential str),
    ExternalAccount(#[debug(skip)] &'credential str),
    ApplicationDefault,
}

#[derive(Debug, Clone)]
enum AccountIdentity {
    DefaultCredentials,
    Configured(Option<String>),
}

#[derive(Debug, Clone)]
pub struct Client {
    credentials: AccessTokenCredentials,
    account_identity: AccountIdentity,
    credential_key: Arc<str>,
    pub cache: Cache,
}

impl Client {
    pub fn connect(credential: Credential<'_>) -> Result<Self, ProviderError> {
        let decode = |json: &str| parse::<Value>(json.as_bytes()).map_err(ProviderError::sdk(Provider::Google, "decode credential"));
        let (built, account_identity) = match credential {
            Credential::ServiceAccount(json) => {
                let key = decode(json)?;
                let email = key.get("client_email").and_then(Value::as_str).map(str::to_owned);
                (service_account::Builder::new(key).with_access_specifier(service_account::AccessSpecifier::from_scopes([SCOPE])).build_access_token_credentials(), AccountIdentity::Configured(email))
            }
            Credential::ExternalAccount(json) => {
                let source = decode(json)?;
                let impersonated =
                    source.get("service_account_impersonation_url").and_then(|url| url.as_str()?.rsplit_once("/serviceAccounts/")?.1.strip_suffix(":generateAccessToken")).map(str::to_owned);
                (external_account::Builder::new(source).with_scopes([SCOPE]).build_access_token_credentials(), AccountIdentity::Configured(impersonated))
            }
            Credential::ApplicationDefault => (ApplicationDefault::scoped(SCOPE), AccountIdentity::DefaultCredentials),
        };
        built
            .map(|credentials| Self { credentials, account_identity, credential_key: Uuid::new_v4().to_string().into(), cache: Cache::default() })
            .map_err(ProviderError::sdk(Provider::Google, "build credential"))
    }

    pub async fn token(&self) -> Result<String, ProviderError> { bearer(&self.credentials).await }

    #[must_use]
    pub fn credentials(&self) -> Credentials { self.credentials.clone().into() }

    #[cfg(feature = "google-secrets")]
    pub async fn secret(&self, name: &str, version: Option<&str>, endpoint: Option<&Url>) -> Result<Option<crate::SecretVersion<SecretSlice<u8>>>, ProviderError> {
        let endpoint = endpoint.map(Url::as_str);
        let builder = google_cloud_secretmanager_v1::client::SecretManagerService::builder();
        let client = self.open_at(endpoint.unwrap_or_default(), endpoint.into_iter().fold(builder, ClientBuilder::with_endpoint)).await?;
        let name = format!("{name}/versions/{}", version.unwrap_or("latest"));
        let request = client.access_secret_version().set_name(&name);
        optional(request.send().await, "read a Secret Manager version")?
            .map(|answer| {
                answer
                    .payload
                    .map(|payload| crate::SecretVersion { value: SecretSlice::from(Vec::from(payload.data)), version: Some(answer.name).filter(|resource| !resource.is_empty()) })
                    .ok_or_else(|| ProviderError::Unusable { provider: Provider::Google, defect: "no secret value", resource: name })
            })
            .transpose()
    }

    pub async fn account(&self) -> Result<Option<String>, ProviderError> {
        const NAME: &str = "name the signed-in account";
        let ambient = async || match credentials::Builder::default().with_scopes([SCOPE]).build_signer() {
            Err(unsigned) if unsigned.is_not_supported() => {
                let login = ApplicationDefault::scoped("https://www.googleapis.com/auth/userinfo.email").map_err(ProviderError::sdk(Provider::Google, NAME))?;
                let client = crate::http::Client::hosted(Provider::Google, "https://openidconnect.googleapis.com/v1")?.authorized("Bearer", &bearer(&login).await?)?;
                Ok(client.get::<Value>(["userinfo"], &[]).await?.get("email").and_then(Value::as_str).map(str::to_owned))
            }
            signer => signer.map_err(ProviderError::sdk(Provider::Google, NAME))?.client_email().await.map(Some).map_err(ProviderError::sdk(Provider::Google, NAME)),
        };
        match &self.account_identity {
            AccountIdentity::DefaultCredentials => self.cache.get("account", ambient).await,
            AccountIdentity::Configured(account) => Ok(account.clone()),
        }
    }

    pub async fn open<F, T>(&self, builder: ClientBuilder<F, Credentials>) -> Result<T, ProviderError>
    where
        F: ClientFactory<Client = T, Credentials = Credentials>,
        T: Clone + Send + Sync + 'static,
    {
        self.open_at("", builder).await
    }

    async fn open_at<F, T>(&self, endpoint: &str, builder: ClientBuilder<F, Credentials>) -> Result<T, ProviderError>
    where
        F: ClientFactory<Client = T, Credentials = Credentials>,
        T: Clone + Send + Sync + 'static,
    {
        let host = if endpoint.is_empty() { HOST } else { endpoint };
        [host, &self.credential_key].into_iter().filter_map(reachability).collect::<Result<(), _>>()?;
        let host = Arc::from(host);
        let retries = ReachabilityRetry { host: Arc::clone(&host), credential_key: Arc::clone(&self.credential_key), policy: RetryThrottling.with_time_limit(Duration::from_mins(2)) };
        let builder = builder.with_credentials(self.credentials()).with_retry_policy(retries).with_retry_throttler(ReachabilityThrottler(AdaptiveThrottler::default(), host));
        self.cache.get(endpoint, async || builder.build().await.map_err(ProviderError::sdk(Provider::Google, "open a Google Cloud client"))).await
    }
}

// --- [APPLICATION_DEFAULT]

#[derive(Debug)]
struct ApplicationDefault(AccessTokenCredentials);

impl ApplicationDefault {
    fn scoped(scope: &str) -> Result<AccessTokenCredentials, build_errors::Error> {
        credentials::Builder::default().with_scopes([scope]).build_access_token_credentials().map(|credentials| Self(credentials).into())
    }

    fn signed_out(failure: CredentialsError) -> CredentialsError {
        let is_metadata = |sent: &reqwest::Error| sent.is_connect() && sent.url().and_then(Url::host_str) == Some("metadata.google.internal");
        if !failure.is_transient() || causes(&failure).filter_map(<dyn error::Error>::downcast_ref).any(is_metadata) {
            let remedy = "Run `gcloud auth application-default login`";
            CredentialsError::from_source(false, ProviderError::SignedOut { provider: Provider::Google, remedy, source: Arc::new(failure) })
        } else {
            failure
        }
    }
}

impl CredentialsProvider for ApplicationDefault {
    async fn headers(&self, extensions: Extensions) -> Result<CacheableResource<HeaderMap>, CredentialsError> { self.0.headers(extensions).await.map_err(Self::signed_out) }

    async fn try_universe_domain(&self) -> Result<Option<String>, CredentialsError> { self.0.try_universe_domain().await.map_err(Self::signed_out) }
}

impl AccessTokenCredentialsProvider for ApplicationDefault {
    async fn access_token(&self) -> Result<AccessToken, CredentialsError> { self.0.access_token().await.map_err(Self::signed_out) }
}

// --- [RETRIES]

#[derive(Debug)]
struct RetryThrottling;

impl RetryPolicy for RetryThrottling {
    fn on_error(&self, state: &RetryState, error: Error) -> RetryResult {
        if status(&error) == Some(StatusCode::TOO_MANY_REQUESTS) { RetryResult::Continue(error) } else { Aip194Strict.on_error(state, error) }
    }
}

#[derive(Debug)]
struct ReachabilityRetry {
    host: Arc<str>,
    credential_key: Arc<str>,
    policy: LimitedElapsedTime<RetryThrottling>,
}

impl RetryPolicy for ReachabilityRetry {
    fn on_error(&self, state: &RetryState, error: Error) -> RetryResult {
        let host = if error.is_authentication() { self.credential_key.as_ref() } else { &self.host };
        let is_unsent = error.is_connect() || ProviderError::shared(&error).is_some() || causes(&error).any(is_unconnected);
        let is_silent = || error.is_timeout() || causes(&error).filter_map(<dyn error::Error>::downcast_ref).any(reqwest::Error::is_request);
        let is_unanswered = is_unsent || state.idempotent && is_silent();
        if error.http_status_code().is_some() || error.status().is_some() {
            record_reachable(host);
        }
        match (reachability(host), self.policy.on_error(state, error)) {
            (Some(Ok(())), flow) => flow,
            (_, flow) if !is_unanswered => flow,
            (None, RetryResult::Continue(unanswered)) if usize::try_from(state.attempt_count).is_ok_and(|attempts| attempts <= REPEATS) => RetryResult::Continue(unanswered),
            (_, RetryResult::Continue(unanswered) | RetryResult::Exhausted(unanswered) | RetryResult::Permanent(unanswered)) => {
                let failure = record_unreachable(Provider::Google, host, ProviderError::sdk(Provider::Google, "connect")(unanswered));
                RetryResult::Permanent(if is_unsent { Error::connect(failure) } else { Error::timeout(failure) })
            }
        }
    }

    fn on_throttle(&self, state: &RetryState, error: Error) -> ThrottleResult { self.policy.on_throttle(state, error) }

    fn remaining_time(&self, state: &RetryState) -> Option<Duration> { self.policy.remaining_time(state) }
}

#[derive(Debug)]
struct ReachabilityThrottler(AdaptiveThrottler, Arc<str>);

impl RetryThrottler for ReachabilityThrottler {
    fn throttle_retry_attempt(&self) -> bool { self.0.throttle_retry_attempt() }

    fn on_retry_failure(&mut self, flow: &RetryResult) { self.0.on_retry_failure(flow); }

    fn on_success(&mut self) {
        record_reachable(&self.1);
        self.0.on_success();
    }
}

// --- [PROJECT_OPERATIONS]

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Service {
    #[cfg(feature = "google-compute")]
    Compute(compute_engine::Location),
    #[cfg(feature = "google-dns")]
    Dns { zone: String },
    #[cfg(feature = "google-dns")]
    ManagedZone { zone: String },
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

    async fn progress(&self, receipt: &OperationReceipt) -> Result<Progress, ProviderError> {
        match receipt.decode::<(String, Service, String)>(Provider::Google)? {
            #[cfg(feature = "google-compute")]
            (project, Service::Compute(location), name) => {
                use google_cloud_compute_v1::model::operation::Status;
                let found = compute_engine::operation(&self.client, project, location, &name).await?;
                let found = found.map(|held| held.to_result().map(|held| held.status).map_err(|failure| failure.to_string()));
                progress("read the Compute Engine operation", &name, found, &Some(Status::Done), &[Some(Status::Pending), Some(Status::Running)])
            }
            #[cfg(feature = "google-dns")]
            (project, Service::Dns { zone }, change) => {
                use google_cloud_dns_v1::model::change::Status;
                let changes = self.client.open(google_cloud_dns_v1::client::Changes::builder()).await?;
                let found = changes.get().set_project(project).set_managed_zone(zone).set_change_id(&change).send().await;
                progress("read the Cloud DNS change", &change, found.map(|held| Ok(held.status)), &Some(Status::Done), &[Some(Status::Pending)])
            }
            #[cfg(feature = "google-dns")]
            (project, Service::ManagedZone { zone }, id) => {
                use google_cloud_dns_v1::model::operation::Status;
                let operations = self.client.open(google_cloud_dns_v1::client::ManagedZoneOperations::builder()).await?;
                let result = operations.get().set_project(project).set_managed_zone(zone).set_operation(&id).send().await;
                progress("read the Cloud DNS zone operation", &id, result.map(|operation| Ok(operation.status)), &Some(Status::Done), &[Some(Status::Pending)])
            }
            #[cfg(feature = "google-sql")]
            (project, Service::Sql, name) => {
                use google_cloud_sql_v1::model::operation::SqlOperationStatus;
                let operations = self.client.open(google_cloud_sql_v1::client::SqlOperationsService::builder()).await?;
                let found = operations.get().set_project(project).set_operation(&name).send().await.map(|held| {
                    let problems = held.error.into_iter().flat_map(|problems| problems.errors).map(|problem| format!("{}: {}", problem.code, problem.message)).collect::<Vec<_>>();
                    if problems.is_empty() { Ok(held.status) } else { Err(problems.join(", ")) }
                });
                progress("read the Cloud SQL operation", &name, found, &SqlOperationStatus::Done, &[SqlOperationStatus::Pending, SqlOperationStatus::Running])
            }
        }
    }
}

impl Project {
    pub fn submitted(&self, service: &Service, name: impl Into<Option<String>>) -> Result<Operation, ProviderError> {
        let missing = || ProviderError::sdk(Provider::Google, "follow the operation")("the answer omitted its name").unconfirmed();
        name.into().filter(|name| !name.is_empty()).map(|name| Operation::new(Provider::Google, serde_json::json!((&self.id, service, name)))).ok_or_else(missing)
    }
}

#[async_trait]
pub trait Mutation: Sized + Send {
    async fn submit(self, project: &Project) -> Result<Operation, ProviderError>;
}

#[cfg(any(feature = "google-compute", feature = "google-sql"))]
macro_rules! mutations {
    ($held:ident, $client:ty, $api:expr, $service:expr, $contended:expr, $($call:ident $request:ty),+) => {$(
        #[async_trait]
        impl Mutation for $request {
            async fn submit($held, project: &Project) -> Result<Operation, ProviderError> {
                let service = $service;
                let (client, request) = (project.client.open(<$client>::builder()).await?, $held.set_project(&project.id));
                let send = async || {
                    let call = client.$call().with_request(request.clone());
                    let sent = google_cloud_gax::options::RequestOptionsBuilder::with_idempotency(call, false).send().await;
                    sent.map_err(write_error(concat!("call ", $api, ".", stringify!($call))))
                };
                project.submitted(&service, Box::pin(crate::polling::uncontended($contended, send)).await?.name)
            }
        }
    )+};
}

#[cfg(feature = "google-compute")]
pub(crate) use mutations;

#[cfg(feature = "google-sql")]
mutations!(
    self,
    google_cloud_sql_v1::client::SqlInstancesService,
    "sqladmin.instances",
    Service::Sql,
    |_| false,
    clone google_cloud_sql_v1::model::SqlInstancesCloneRequest,
    delete google_cloud_sql_v1::model::SqlInstancesDeleteRequest,
    insert google_cloud_sql_v1::model::SqlInstancesInsertRequest,
    patch google_cloud_sql_v1::model::SqlInstancesPatchRequest,
    restore_backup google_cloud_sql_v1::model::SqlInstancesRestoreBackupRequest,
    update google_cloud_sql_v1::model::SqlInstancesUpdateRequest
);

#[cfg(feature = "google-sql")]
mutations!(self, google_cloud_sql_v1::client::SqlUsersService, "sqladmin.users", Service::Sql, |_| false, update google_cloud_sql_v1::model::SqlUsersUpdateRequest);

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn bearer(credentials: &AccessTokenCredentials) -> Result<String, ProviderError> {
    credentials.access_token().await.map(|issued| issued.token).map_err(ProviderError::sdk(Provider::Google, "issue an access token"))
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
fn progress<Status>(reading: &'static str, name: &str, found: Result<Result<Status, String>, Error>, done: &Status, underway: &[Status]) -> Result<Progress, ProviderError>
where Status: core::fmt::Debug + PartialEq {
    match optional(found, reading)? {
        None => Ok(Progress::Expired),
        Some(Err(reason)) => Ok(Progress::Failed { reason }),
        Some(Ok(status)) if status == *done => Ok(Progress::Finished),
        Some(Ok(status)) if underway.contains(&status) => Ok(Progress::Pending { after: None }),
        Some(Ok(status)) =>
            Err(ProviderError::sdk(Provider::Google, reading)(format!("the status of {name} is {status:?}, which is neither done nor underway. Look at it in the Google Cloud console"))),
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
