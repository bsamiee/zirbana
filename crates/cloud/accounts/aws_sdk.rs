use core::error;
use std::sync::LazyLock;

use aws_credential_types::Credentials;
use aws_credential_types::provider::{ProvideCredentials, error::CredentialsError};
use aws_runtime::retries::classifiers::THROTTLING_ERRORS;
use aws_smithy_http_client::tls::{self, TlsContext, rustls_provider::CryptoMode};
use aws_smithy_http_client::{Builder, Connector, proxy::ProxyConfig};
use aws_smithy_runtime_api::client::behavior_version::BehaviorVersion;
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::interceptors::context::InterceptorContext;
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse, OrchestratorError};
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_runtime_api::client::retries::classifiers::{ClassifyRetry, RetryAction, RetryClassifierPriority, RetryReason};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::{byte_stream::ByteStream, error::metadata::ProvideErrorMetadata, retry::ErrorKind};
use aws_types::sdk_config::{self, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_types::{SdkConfig, region::Region};
use reqwest::StatusCode;

use crate::errors::{Answer, ProviderError, Refusal, causes, completion};
use crate::http::retry_after;
use crate::provider::{Login, Provider};

// --- [MODULES] -------------------------------------------------------------------------

pub mod policies;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessKey<'credential> {
    pub id: &'credential str,
    #[debug(skip)]
    pub secret: &'credential str,
    #[debug(skip)]
    pub session_token: Option<&'credential str>,
}

impl AccessKey<'_> {
    pub fn credentials(self) -> Credentials { Credentials::new(self.id, self.secret, self.session_token.map(str::to_owned), None, "configured") }

    pub fn config(self, endpoint: &str, region: &str) -> sdk_config::Builder {
        SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(http_client())
            .endpoint_url(endpoint)
            .region(Region::new(region.to_owned()))
            .credentials_provider(SharedCredentialsProvider::new(self.credentials()))
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
    }

    pub fn login(self) -> Result<Login, Refusal> {
        let lasting = self.session_token.is_none().then(|| Login::AccessKey { id: self.id.to_owned(), secret: self.secret.into() });
        lasting.ok_or(Refusal::Unsupported("its access key has a session token, which ends. Supply one without"))
    }
}

#[derive(Debug)]
pub struct SafeMutationRetries;

impl ClassifyRetry for SafeMutationRetries {
    fn classify_retry(&self, _: &InterceptorContext) -> RetryAction { RetryAction::NoActionIndicated }

    fn classify_retry_v2(&self, context: &InterceptorContext, previous: &RetryAction) -> RetryAction {
        let is_unsent = || context.output_or_error().and_then(Result::err).and_then(OrchestratorError::as_connector_error).is_some_and(|failure| Answer::of(failure).is_unsent);
        match previous {
            RetryAction::RetryIndicated(RetryReason::RetryableError { kind: ErrorKind::ThrottlingError, .. }) => RetryAction::NoActionIndicated,
            RetryAction::RetryIndicated(_) if is_unsent() => RetryAction::NoActionIndicated,
            _ => RetryAction::RetryForbidden,
        }
    }

    fn name(&self) -> &'static str { stringify!(SafeMutationRetries) }

    fn priority(&self) -> RetryClassifierPriority { RetryClassifierPriority::run_after(RetryClassifierPriority::transient_error_classifier()) }
}

#[derive(Debug)]
struct Redacting(SharedHttpConnector);

impl HttpConnector for Redacting {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let token = request.headers().get("x-amz-security-token").map(str::to_owned);
        let answered = self.0.call(request);
        HttpConnectorFuture::new(async move {
            let mut answer = answered.await?;
            if let Some(token) = token.filter(|_| !answer.status().is_success()) {
                let body = ByteStream::new(answer.take_body()).collect().await.map_err(|broken| ConnectorError::io(broken.into()))?;
                *answer.body_mut() = String::from_utf8_lossy(&body.into_bytes()).replace(&token, "…").into();
                answer.headers_mut().remove("content-length");
            }
            Ok(answer)
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn http_client() -> SharedHttpClient {
    static CLIENT: LazyLock<SharedHttpClient> = LazyLock::new(|| http_client_with(ProxyConfig::from_env(), TlsContext::default()));
    CLIENT.clone()
}

pub fn http_client_with(proxy: ProxyConfig, trust: TlsContext) -> SharedHttpClient {
    let pooled = Builder::new().build_with_connector_fn(move |settings, components| {
        let mut builder = Connector::builder().proxy_config(proxy.clone()).tls_provider(tls::Provider::Rustls(CryptoMode::AwsLc)).tls_context(trust.clone());
        builder.set_connector_settings(settings.cloned()).set_sleep_impl(components.and_then(RuntimeComponents::sleep_impl));
        builder.build()
    });
    http_client_fn(move |settings, components| SharedHttpConnector::new(Redacting(pooled.http_connector(settings, components))))
}

pub async fn credentials(provider: Provider, config: &SdkConfig) -> Result<Credentials, ProviderError> {
    let issuer = config.credentials_provider().ok_or_else(|| provider.refuse("the request", "its configuration has no source of credentials"))?;
    issuer.provide_credentials().await.map_err(ProviderError::sdk(provider, "issue credentials"))
}

pub fn status(code: &str) -> Option<StatusCode> {
    match code {
        "AuthFailure" | "ExpiredToken" | "ExpiredTokenException" | "InvalidAccessKeyId" | "InvalidClientTokenId" | "UnrecognizedClientException" => Some(StatusCode::UNAUTHORIZED),
        "AccessDenied" | "AccessDeniedException" | "SignatureDoesNotMatch" | "UnauthorizedOperation" => Some(StatusCode::FORBIDDEN),
        "MethodNotAllowed" => Some(StatusCode::METHOD_NOT_ALLOWED),
        "NotImplemented" => Some(StatusCode::NOT_IMPLEMENTED),
        "PreconditionFailed" => Some(StatusCode::PRECONDITION_FAILED),
        "ConditionalRequestConflict" | "DependencyViolation" => Some(StatusCode::CONFLICT),
        code if code.starts_with("Incorrect") || code.ends_with("InUse") => Some(StatusCode::CONFLICT),
        code if code.contains("NotFound") || code.starts_with("NoSuch") => Some(StatusCode::NOT_FOUND),
        code => THROTTLING_ERRORS.contains(&code).then_some(StatusCode::TOO_MANY_REQUESTS),
    }
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let failure = cause.downcast_ref::<CredentialsError>()?;
    let is_refused = causes(failure).filter_map(<dyn error::Error>::downcast_ref).any(|failure: &CredentialsError| {
        matches!(failure, CredentialsError::CredentialsNotLoaded(_) | CredentialsError::InvalidConfiguration(_) | CredentialsError::NonRecoverable(_) | CredentialsError::SourceExpired(_))
    });
    Some(Answer::unissued(is_refused))
}

pub fn read_error<E>(provider: Provider) -> impl Fn(SdkError<E, HttpResponse>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let answer = Answer::of(&source);
        let status = response_status(&source).or(answer.status);
        let after = source.raw_response().and_then(|response| retry_after(|name| response.headers().get(name))).or(answer.after);
        Answer { status, after, ..answer }.error(provider, completion::<E>("Error"), source)
    }
}

pub fn write_error<E>(provider: Provider) -> impl Fn(SdkError<E, HttpResponse>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let is_refused = matches!(source, SdkError::ConstructionFailure(_)) || code(&source).is_some_and(|code| code.starts_with("Insufficient"));
        let error = read_error(provider)(source);
        if is_refused { error } else { error.mutation() }
    }
}

fn code<E: ProvideErrorMetadata>(source: &SdkError<E, HttpResponse>) -> Option<&str> { source.as_service_error()?.code() }

pub(crate) fn response_status<E: ProvideErrorMetadata>(source: &SdkError<E, HttpResponse>) -> Option<StatusCode> {
    code(source).and_then(status).or_else(|| StatusCode::from_u16(source.raw_response()?.status().as_u16()).ok())
}
