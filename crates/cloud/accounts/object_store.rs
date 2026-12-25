use core::error;

use async_trait::async_trait;
use object_store::client::{HttpClient, HttpConnector, HttpError, HttpRequest, HttpResponse, HttpService, ReqwestConnector};
use object_store::{ClientOptions, Error, Result, RetryError};
use reqwest::StatusCode;

use crate::errors::Answer;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct RedactingConnector;

impl HttpConnector for RedactingConnector {
    fn connect(&self, options: &ClientOptions) -> Result<HttpClient> { ReqwestConnector::default().connect(options).map(|client| HttpClient::new(Redacting(client))) }
}

#[derive(Debug)]
struct Redacting(HttpClient);

#[async_trait]
impl HttpService for Redacting {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let token = request.headers().get("x-amz-security-token").and_then(|token| token.to_str().ok()).map(str::to_owned);
        let answer = self.0.execute(request).await?;
        let Some(token) = token.filter(|_| !answer.status().is_success()) else { return Ok(answer) };
        let (head, body) = answer.into_parts();
        let body = String::from_utf8_lossy(&body.bytes().await?).replace(&token, "…");
        Ok(HttpResponse::from_parts(head, body.into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn status(error: &Error) -> Option<StatusCode> { Answer::of(error).status }

pub(crate) fn answer(cause: &(dyn error::Error + 'static)) -> Option<Answer> {
    let status = match cause.downcast_ref() {
        Some(Error::NotFound { .. }) => Some(StatusCode::NOT_FOUND),
        Some(Error::PermissionDenied { .. }) => Some(StatusCode::FORBIDDEN),
        Some(Error::Unauthenticated { .. }) => Some(StatusCode::UNAUTHORIZED),
        Some(Error::AlreadyExists { .. }) => Some(StatusCode::CONFLICT),
        Some(Error::Precondition { .. }) => Some(StatusCode::PRECONDITION_FAILED),
        _ => cause.downcast_ref().and_then(RetryError::status),
    };
    status.map(|_| Answer { status, ..Answer::default() })
}
