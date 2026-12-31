use http::StatusCode;
use rstest::rstest;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::reply;

use crate::{BUCKET, R2, S3, STORE, storage};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "111122223333";

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::s3_with_the_expected_account(S3, StatusCode::OK, OWNER, Some(true))]
#[case::s3_with_another_account(S3, StatusCode::OK, "444455556666", Some(false))]
#[case::s3_with_a_key_that_may_not_list(S3, StatusCode::FORBIDDEN, OWNER, None)]
#[case::r2_with_the_expected_account(R2, StatusCode::FORBIDDEN, "0a1b", Some(true))]
#[case::r2_in_a_jurisdiction_with_another_account("https://0a1b.fedramp-high.r2.cloudflarestorage.com/", StatusCode::FORBIDDEN, "2c3d", Some(false))]
#[case::a_store_of_unknown_make(STORE, StatusCode::OK, OWNER, None)]
#[tokio::test]
async fn a_bucket_answers_for_its_account_as_far_as_its_store_tells(#[case] url: &str, #[case] listing: StatusCode, #[case] account: &str, #[case] want: Option<bool>) -> Result<(), ProviderError> {
    let storage = storage(url, move |request| {
        let another = request.headers().get("x-amz-expected-bucket-owner").filter(|owner| owner.as_bytes() != OWNER.as_bytes());
        Some(reply(another.map_or(listing, |_| StatusCode::FORBIDDEN), ""))
    });
    assert_eq!(storage.is_held_by(BUCKET, account).await?, want, "{url} against {account}");
    Ok(())
}
