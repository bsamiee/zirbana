use core::error;
use std::sync::OnceLock;

use aws_credential_types::Credentials;
use aws_credential_types::provider::error::CredentialsError;
use aws_runtime::retries::classifiers::THROTTLING_ERRORS;
use aws_smithy_http_client::proxy::ProxyConfig;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use aws_smithy_http_client::{Builder, Connector, tls};
use aws_smithy_runtime_api::client::http::{HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::interceptors::context::InterceptorContext;
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse, OrchestratorError};
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_runtime_api::client::retries::classifiers::{ClassifyRetry, RetryAction, RetryClassifierPriority, RetryReason};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::byte_stream::ByteStream;
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::retry::ErrorKind;
use reqwest::StatusCode;

use crate::errors::{Answer, ProviderError};
use crate::http::retry_after;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessKey<'credential> {
    pub id: &'credential str,
    pub secret: &'credential str,
    pub session_token: Option<&'credential str>,
}

impl AccessKey<'_> {
    #[must_use]
    pub fn credentials(self) -> Credentials { Credentials::new(self.id, self.secret, self.session_token.map(str::to_owned), None, "configured") }
}

#[derive(Debug)]
pub struct ThrottledAlone;

impl ClassifyRetry for ThrottledAlone {
    fn classify_retry(&self, _: &InterceptorContext) -> RetryAction { RetryAction::NoActionIndicated }

    fn classify_retry_v2(&self, context: &InterceptorContext, previous: &RetryAction) -> RetryAction {
        let is_unsent = || context.output_or_error().and_then(Result::err).and_then(OrchestratorError::as_connector_error).is_some_and(|failure| Answer::of(failure).is_unsent);
        match previous {
            RetryAction::RetryIndicated(RetryReason::RetryableError { kind: ErrorKind::ThrottlingError, .. }) => RetryAction::NoActionIndicated,
            RetryAction::RetryIndicated(_) if is_unsent() => RetryAction::NoActionIndicated,
            _ => RetryAction::RetryForbidden,
        }
    }

    fn name(&self) -> &'static str { "ThrottledAlone" }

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

#[must_use]
pub fn http_client() -> SharedHttpClient {
    static CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    let connector = |settings: Option<&HttpConnectorSettings>, components: Option<&RuntimeComponents>| {
        let mut builder = Connector::builder().proxy_config(ProxyConfig::from_env()).tls_provider(tls::Provider::Rustls(CryptoMode::AwsLc));
        builder.set_connector_settings(settings.cloned()).set_sleep_impl(components.and_then(RuntimeComponents::sleep_impl));
        builder.build()
    };
    let shared = || {
        let pooled = Builder::new().build_with_connector_fn(connector);
        http_client_fn(move |settings, components| SharedHttpConnector::new(Redacting(pooled.http_connector(settings, components))))
    };
    CLIENT.get_or_init(shared).clone()
}

#[must_use]
pub fn status(code: &str) -> Option<StatusCode> {
    match code {
        "AuthFailure" | "ExpiredToken" | "ExpiredTokenException" | "InvalidAccessKeyId" | "InvalidClientTokenId" | "UnrecognizedClientException" => Some(StatusCode::UNAUTHORIZED),
        "AccessDenied" | "AccessDeniedException" | "SignatureDoesNotMatch" | "UnauthorizedOperation" => Some(StatusCode::FORBIDDEN),
        "MethodNotAllowed" => Some(StatusCode::METHOD_NOT_ALLOWED),
        "NotImplemented" => Some(StatusCode::NOT_IMPLEMENTED),
        "PreconditionFailed" => Some(StatusCode::PRECONDITION_FAILED),
        "DependencyViolation" => Some(StatusCode::CONFLICT),
        code if code.starts_with("Incorrect") || code.ends_with("InUse") => Some(StatusCode::CONFLICT),
        code if code.contains("NotFound") || code.starts_with("NoSuch") => Some(StatusCode::NOT_FOUND),
        code => THROTTLING_ERRORS.contains(&code).then_some(StatusCode::TOO_MANY_REQUESTS),
    }
}

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let failure = cause.downcast_ref()?;
    Some(Answer::unissued(matches!(
        failure,
        CredentialsError::CredentialsNotLoaded(_) | CredentialsError::InvalidConfiguration(_) | CredentialsError::NonRecoverable(_) | CredentialsError::SourceExpired(_)
    )))
}

pub fn read_error<E>(provider: Provider, operation: &'static str) -> impl Fn(SdkError<E, HttpResponse>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let (answered, failure) = (source.raw_response(), Answer::of(&source));
        let status = code(&source).and_then(status).or_else(|| StatusCode::from_u16(answered?.status().as_u16()).ok()).or(failure.status);
        let after = answered.and_then(|answer| retry_after(|name| answer.headers().get(name)));
        ProviderError::unreachable(&source).unwrap_or_else(|| ProviderError::Sdk { provider, operation, status, after, source: Box::new(source) })
    }
}

pub fn write_error<E>(provider: Provider, operation: &'static str) -> impl Fn(SdkError<E, HttpResponse>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let is_refused = matches!(source, SdkError::ConstructionFailure(_)) || code(&source).is_some_and(|code| code.starts_with("Insufficient"));
        let error = read_error(provider, operation)(source);
        if is_refused { error } else { error.mutation() }
    }
}

fn code<E: ProvideErrorMetadata>(source: &SdkError<E, HttpResponse>) -> Option<&str> { source.as_service_error()?.code() }
