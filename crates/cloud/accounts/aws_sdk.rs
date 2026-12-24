use core::{error, iter};

use aws_credential_types::provider::error::CredentialsError;
use aws_runtime::retries::classifiers::THROTTLING_ERRORS;
use aws_smithy_runtime_api::client::interceptors::context::InterceptorContext;
use aws_smithy_runtime_api::client::orchestrator::HttpResponse;
use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::client::retries::classifiers::{ClassifyRetry, RetryAction, RetryClassifierPriority, RetryReason};
use aws_smithy_types::error::metadata::ProvideErrorMetadata;
use aws_smithy_types::retry::ErrorKind;
use reqwest::StatusCode;

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ThrottledAlone;

impl ClassifyRetry for ThrottledAlone {
    fn classify_retry(&self, _: &InterceptorContext) -> RetryAction { RetryAction::NoActionIndicated }

    fn classify_retry_v2(&self, _: &InterceptorContext, previous: &RetryAction) -> RetryAction {
        match previous {
            RetryAction::RetryIndicated(RetryReason::RetryableError { kind: ErrorKind::ThrottlingError, .. }) => RetryAction::NoActionIndicated,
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
        code => THROTTLING_ERRORS.contains(&code).then_some(StatusCode::TOO_MANY_REQUESTS),
    }
}

pub fn read_error<E>(provider: Provider, operation: &'static str) -> impl Fn(SdkError<E, HttpResponse>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let answered = || StatusCode::from_u16(source.raw_response()?.status().as_u16()).ok();
        let status = source.as_service_error().and_then(ProvideErrorMetadata::code).and_then(status).or_else(answered);
        ProviderError::Sdk { provider, operation, status, after: None, source: Box::new(source) }
    }
}

pub fn write_error<E>(provider: Provider, operation: &'static str) -> impl Fn(SdkError<E, HttpResponse>) -> ProviderError
where E: ProvideErrorMetadata + error::Error + Send + Sync + 'static {
    move |source| {
        let rejected = matches!(source, SdkError::ConstructionFailure(_))
            || iter::successors(Some(&source as &(dyn error::Error + 'static)), |cause| cause.source()).any(<dyn error::Error>::is::<CredentialsError>)
            || matches!(
                source.as_service_error().and_then(ProvideErrorMetadata::code),
                Some("InsufficientInstanceCapacity" | "InstanceLimitExceeded" | "VcpuLimitExceeded" | "InsufficientFreeAddressesInSubnet")
            );
        let error = read_error(provider, operation)(source);
        if rejected { error } else { error.mutation() }
    }
}
