use core::error;

use object_store::{Error, RetryError};
use reqwest::StatusCode;

use crate::errors::Answer;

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
