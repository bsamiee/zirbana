use core::error;

use aws_credential_types::Credentials;
use aws_credential_types::provider::error::CredentialsError;
use aws_runtime::retries::classifiers::THROTTLING_ERRORS;
use aws_smithy_runtime_api::client::interceptors::context::InterceptorContext;
use aws_smithy_runtime_api::client::orchestrator::{HttpResponse, OrchestratorError};
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::client::retries::classifiers::{ClassifyRetry, RetryAction, RetryClassifierPriority, RetryReason};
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

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    Some(Answer::unissued(matches!(failure, CredentialsError::CredentialsNotLoaded(_) | CredentialsError::InvalidConfiguration(_) | CredentialsError::NonRecoverable(_) | CredentialsError::SourceExpired(_))))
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
