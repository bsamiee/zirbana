use core::error;

use futures::{Stream, stream};
use google_cloud_auth::credentials::{self, Credentials, external_account, service_account};
use google_cloud_gax::client_builder;
use google_cloud_gax::error::rpc::Code;
use google_cloud_gax::paginator::ItemPaginator;
use google_cloud_gax::paginator::internal::PageableResponse;
use reqwest::StatusCode;

use crate::cache::Cache;
use crate::errors::{Answer, ProviderError};
use crate::http::parse;
use crate::provider::Provider;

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

    pub async fn open<T>(&self, build: impl AsyncFnOnce(Credentials) -> Result<T, client_builder::Error>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        self.cached("", async || build(self.credentials.clone()).await.map_err(ProviderError::sdk(Provider::Google, "open a Google Cloud client"))).await
    }

    pub async fn cached<T>(&self, key: &str, load: impl AsyncFnOnce() -> Result<T, ProviderError>) -> Result<T, ProviderError>
    where T: Clone + Send + Sync + 'static {
        self.cache.get(Provider::Google, key, load).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn optional<T>(answer: Result<T, google_cloud_gax::error::Error>, operation: &'static str) -> Result<Option<T>, ProviderError> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(error) if status(&error) == Some(StatusCode::NOT_FOUND) => Ok(None),
        Err(error) => Err(ProviderError::sdk(Provider::Google, operation)(error)),
    }
}

pub fn items<Page>(pages: impl ItemPaginator<Page, google_cloud_gax::error::Error>) -> impl Stream<Item = Result<Page::PageItem, google_cloud_gax::error::Error>> + Send
where Page: PageableResponse {
    stream::unfold(pages, async |mut held| held.next().await.map(|item| (item, held)))
}

pub fn write_error(operation: &'static str) -> impl Fn(google_cloud_gax::error::Error) -> ProviderError { move |source| ProviderError::sdk(Provider::Google, operation)(source).mutation() }

pub(crate) fn answer(source: &(dyn error::Error + 'static)) -> Option<Answer> {
    let failure = source.downcast_ref::<google_cloud_gax::error::Error>()?;
    Some(Answer { status: status(failure), code: failure.status().map(|report| report.code.name().to_owned()), unsent: failure.is_binding() || failure.is_serialization() })
}

fn status(failure: &google_cloud_gax::error::Error) -> Option<StatusCode> {
    failure.http_status_code().and_then(|status| StatusCode::from_u16(status).ok()).or_else(|| match failure.status()?.code {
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
