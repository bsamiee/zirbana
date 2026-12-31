use core::{error::Error, time::Duration};
use std::io::ErrorKind;

use aws_credential_types::provider::error::CredentialsError;
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_runtime_api::http::Response;
use aws_smithy_types::{body::SdkBody, error::ErrorMetadata};
use bytes::Bytes;
use google_cloud_gax::{error, error::rpc::Status};
use reqwest::StatusCode;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use rstest::rstest;
use zirbana_accounts::{Provider, ProviderError, aws_sdk, google};

// --- [FIXTURES] ------------------------------------------------------------------------

fn amazon(code: &str) -> ProviderError {
    let answer = Response::new(StatusCode::SERVICE_UNAVAILABLE.into(), SdkBody::empty());
    aws_sdk::write_error(Provider::Aws)(SdkError::service_error(ErrorMetadata::builder().code(code).build(), answer))
}

fn unanswered(failure: ConnectorError) -> ProviderError { aws_sdk::write_error(Provider::Aws)(SdkError::<ErrorMetadata, _>::dispatch_failure(failure)) }

fn cloud(failure: error::Error) -> ProviderError { google::write_error("insert the instance")(failure) }

fn exhausted(seconds: u64) -> error::Error { error::Error::exhausted(error::Error::http(429, HeaderMap::from_iter([(RETRY_AFTER, seconds.into())]), Bytes::new())) }

fn forbidden(body: &'static str) -> ProviderError {
    let status = Status::try_from(&Bytes::from_static(body.as_bytes())).unwrap_or_default();
    cloud(error::Error::service_with_http_metadata(status, Some(403), None))
}

fn stored(source: impl Into<Box<dyn Error + Send + Sync>>) -> ProviderError {
    let failure = object_store::Error::Generic { store: "account", source: source.into() };
    ProviderError::sdk(Provider::Google, "write the object")(failure).mutation()
}

fn unissued(is_transient: bool, reason: &'static str) -> ProviderError { ProviderError::sdk(Provider::Google, "issue an access token")(error::CredentialsError::from_msg(is_transient, reason)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::aws_throttles_with_a_503(amazon("RequestLimitExceeded"), ErrorKind::ResourceBusy, true)]
#[case::aws_has_no_capacity(amazon("InsufficientAddressCapacity"), ErrorKind::Other, true)]
#[case::aws_fails(amazon("InternalError"), ErrorKind::Other, false)]
#[case::aws_without_a_login(unanswered(ConnectorError::other(CredentialsError::not_loaded("no profile").into(), None)), ErrorKind::PermissionDenied, true)]
#[case::aws_ends_the_connection(unanswered(ConnectorError::io("connection reset by peer".into())), ErrorKind::Other, false)]
#[case::google_throttles_with_a_403(
    forbidden(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"domain":"usageLimits","reason":"rateLimitExceeded"}]}}"#),
    ErrorKind::ResourceBusy,
    true
)]
#[case::google_runs_as_many_operations_as_it_allows(
    forbidden(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"CONCURRENT_OPERATIONS_QUOTA_EXCEEDED"}]}}"#),
    ErrorKind::ResourceBusy,
    true
)]
#[case::google_forbids_it(forbidden(r#"{"error":{"code":403,"message":"Required permission","errors":[{"domain":"global","reason":"forbidden"}]}}"#), ErrorKind::PermissionDenied, true)]
#[case::google_does_not_answer(cloud(error::Error::timeout("no answer within a minute")), ErrorKind::TimedOut, false)]
#[case::google_throttles_until_retries_run_out(cloud(exhausted(7)), ErrorKind::ResourceBusy, true, Some(Duration::from_secs(7)))]
#[case::google_without_a_login(cloud(error::Error::authentication(error::CredentialsError::from_msg(false, "invalid_grant"))), ErrorKind::PermissionDenied, true)]
#[case::bucket_without_a_login(stored(unissued(false, "invalid_grant")), ErrorKind::PermissionDenied, true)]
#[case::bucket_whose_token_server_is_out_of_reach(stored(unissued(true, "connection reset by peer")), ErrorKind::HostUnreachable, true)]
#[case::bucket_that_ends_the_connection(stored("connection reset by peer"), ErrorKind::Other, false)]
fn a_failed_change_says_whose_turn_it_is_and_whether_it_can_have_taken_place(
    #[case] failure: ProviderError,
    #[case] kind: ErrorKind,
    #[case] rejected: bool,
    #[case(default(None))] after: Option<Duration>,
) {
    assert_eq!((failure.kind(), failure.is_rejected(), failure.retry_after()), (kind, rejected, after), "{failure}");
}
