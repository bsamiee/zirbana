use core::time::Duration;
use core::{error::Error, iter::repeat_n};
use std::io::ErrorKind;

use aws_credential_types::provider::error::CredentialsError;
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_runtime_api::http::Response;
use aws_smithy_types::{body::SdkBody, error::ErrorMetadata};
use bytes::Bytes;
use google_cloud_gax::{error, error::rpc::Status};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode, Url};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::{Call, Provider, ProviderError, aws_sdk, cloudflare, google};
use zirbana_accounts_tests::Outcome;

use crate::fixtures::{answer, serve};

// --- [FIXTURES] ------------------------------------------------------------------------

fn answered(provider: Provider, status: StatusCode) -> Outcome<ProviderError> {
    let call = Box::new(Call { provider, method: Method::POST, endpoint: Url::parse("https://api.example.com/")? });
    Ok(ProviderError::Answered { call, status, after: None, codes: Vec::new(), body: String::new() }.mutation())
}

fn amazon(code: &str) -> Outcome<ProviderError> {
    let answer = Response::new(503_u16.try_into()?, SdkBody::empty());
    Ok(aws_sdk::write_error(Provider::Aws)(SdkError::service_error(ErrorMetadata::builder().code(code).build(), answer)))
}

fn unanswered(failure: ConnectorError) -> ProviderError { aws_sdk::write_error(Provider::Aws)(SdkError::<ErrorMetadata, _>::dispatch_failure(failure)) }

fn cloud(failure: error::Error) -> ProviderError { google::write_error("insert the instance")(failure) }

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
#[case::plan_of_neon_that_lacks_the_request(answered(Provider::Neon, StatusCode::PRECONDITION_FAILED), ErrorKind::Unsupported, true)]
#[case::object_at_azure_that_changed_since_it_was_read(answered(Provider::Azure, StatusCode::PRECONDITION_FAILED), ErrorKind::ResourceBusy, true)]
#[case::aws_throttles_with_a_503(amazon("RequestLimitExceeded"), ErrorKind::ResourceBusy, true)]
#[case::aws_has_no_capacity(amazon("InsufficientAddressCapacity"), ErrorKind::Other, true)]
#[case::aws_fails(amazon("InternalError"), ErrorKind::Other, false)]
#[case::aws_without_a_login(Ok(unanswered(ConnectorError::other(CredentialsError::not_loaded("no profile").into(), None))), ErrorKind::PermissionDenied, true)]
#[case::aws_ends_the_connection(Ok(unanswered(ConnectorError::io("connection reset by peer".into()))), ErrorKind::Other, false)]
#[case::google_throttles_with_a_403(
    Ok(forbidden(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"domain":"usageLimits","reason":"rateLimitExceeded"}]}}"#)),
    ErrorKind::ResourceBusy,
    true
)]
#[case::google_runs_as_many_operations_as_it_allows(
    Ok(forbidden(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"CONCURRENT_OPERATIONS_QUOTA_EXCEEDED"}]}}"#)),
    ErrorKind::ResourceBusy,
    true
)]
#[case::google_forbids_it(Ok(forbidden(r#"{"error":{"code":403,"message":"Required permission","errors":[{"domain":"global","reason":"forbidden"}]}}"#)), ErrorKind::PermissionDenied, true)]
#[case::google_does_not_answer(Ok(cloud(error::Error::timeout("no answer within a minute"))), ErrorKind::Other, false)]
#[case::google_is_overloaded_to_the_end(Ok(cloud(error::Error::exhausted(error::Error::http(503, HeaderMap::new(), Bytes::new())))), ErrorKind::Other, false)]
#[case::google_without_a_login(Ok(cloud(error::Error::authentication(error::CredentialsError::from_msg(false, "invalid_grant")))), ErrorKind::PermissionDenied, true)]
#[case::bucket_without_a_login(Ok(stored(unissued(false, "invalid_grant"))), ErrorKind::PermissionDenied, true)]
#[case::bucket_whose_token_server_is_out_of_reach(Ok(stored(unissued(true, "connection reset by peer"))), ErrorKind::ConnectionRefused, true)]
#[case::bucket_that_ends_the_connection(Ok(stored("connection reset by peer")), ErrorKind::Other, false)]
fn a_failed_change_says_whose_turn_it_is_and_whether_it_can_have_taken_place(#[case] failure: Outcome<ProviderError>, #[case] kind: ErrorKind, #[case] rejected: bool) -> Outcome {
    let failure = failure?;
    assert_eq!((failure.kind(), failure.is_rejected()), (kind, rejected), "{failure}");
    Ok(())
}

#[test]
fn google_preserves_retry_after_when_retries_run_out() {
    let throttled = error::Error::http(429, HeaderMap::from_iter([(RETRY_AFTER, 7.into())]), Bytes::new());
    let failure = google::write_error("insert the instance")(error::Error::exhausted(throttled));
    assert_eq!((failure.status(), failure.is_rejected(), failure.retry_after()), (Some(StatusCode::TOO_MANY_REQUESTS), true, Some(Duration::from_secs(7))));
}

#[tokio::test(start_paused = true)]
async fn cloudflare_says_why_it_refuses_a_change_and_a_deletion() -> Outcome {
    let cause = json!({ "code": 9_021, "message": "Invalid TTL. Must be between 60 and 86400 seconds, or 1 for automatic" });
    let body = json!({ "success": false, "errors": [{ "code": 1_004, "message": "DNS Validation Error", "error_chain": [cause] }], "messages": [], "result": null });
    let (client, requests) = serve(repeat_n(answer("400 Bad Request", &body.to_string()), 2))?;
    let client = cloudflare::Client::from(client);
    let changed = client.submit(Method::POST, ["zones", "1", "dns_records"], None::<&Value>).await;
    for refused in [changed, client.delete(["zones", "1"]).await] {
        let error = refused.err().ok_or("unexpected mutation success")?;
        assert_eq!((error.is_rejected(), error.codes()), (true, [1_004, 9_021].as_slice()), "{error}");
    }
    requests().map(drop)
}
