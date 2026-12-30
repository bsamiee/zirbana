use aws_sdk_s3::primitives::SdkBody;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use http::StatusCode;
use rstest::rstest;
use zirbana_accounts::{ProviderError, aws_sdk::AccessKey};
use zirbana_object_storage::{ObjectStorage, buckets::Holder};

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: &str = "111122223333";

#[derive(Debug, Clone, Copy)]
struct Account {
    admits_key: bool,
}

impl HttpConnector for Account {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let is_owner = request.headers().get("x-amz-expected-bucket-owner").is_none_or(|expected| expected == OWNER);
        let status = if self.admits_key && is_owner { StatusCode::OK } else { StatusCode::FORBIDDEN };
        HttpConnectorFuture::ready(Ok(HttpResponse::new(status.into(), SdkBody::empty())))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::s3_with_the_expected_account("https://s3.eu-central-1.amazonaws.com", true, OWNER, Holder::Expected)]
#[case::s3_with_another_account("https://s3.eu-central-1.amazonaws.com", true, "444455556666", Holder::Another)]
#[case::s3_with_a_key_that_may_not_list("https://s3.eu-central-1.amazonaws.com", false, OWNER, Holder::Unknown)]
#[case::r2_with_the_expected_account("https://0a1b.r2.cloudflarestorage.com", false, "0a1b", Holder::Expected)]
#[case::r2_in_a_jurisdiction_with_another_account("https://0a1b.fedramp-high.r2.cloudflarestorage.com/", false, "2c3d", Holder::Another)]
#[case::spaces("https://fra1.digitaloceanspaces.com", false, OWNER, Holder::Unknown)]
#[case::a_server_of_an_office("http://10.0.0.8:9000", false, OWNER, Holder::Unknown)]
#[tokio::test]
async fn a_bucket_answers_for_its_account_as_far_as_its_store_tells(#[case] url: &str, #[case] admits_key: bool, #[case] account: &str, #[case] want: Holder) -> Result<(), ProviderError> {
    let key = AccessKey { id: "id", secret: "secret", session_token: None };
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(Account { admits_key }));
    let storage = ObjectStorage::from_url(url, "eu-central-1", key).configured(|config| config.http_client(client));
    assert_eq!(storage.holder("files", account).await?, want, "{url} against {account}");
    Ok(())
}
