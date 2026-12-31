use std::env;

use aws_sdk_s3::config::retry::RetryConfig;
use http::StatusCode;
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use rstest::rstest;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::{Answers, Outcome, online, reply};
use zirbana_object_storage::{Endpoint, REGION};

use crate::{BUCKET, KEY, R2, S3, STORE, storage};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "111122223333";

// --- [FIXTURES] ------------------------------------------------------------------------

fn other_authority() -> Result<String, rcgen::Error> {
    let mut authority = CertificateParams::default();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    Ok(authority.self_signed(&KeyPair::generate()?)?.pem())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::next_authority_beside_the_former(|own, other| format!("{other}{own}"), true)]
#[case::another_authority(|_, other| other, false)]
#[case::no_certificate(|_, _| String::new(), false)]
#[case::broken_certificate(|_, _| "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_owned(), false)]
fn a_store_is_trusted_by_the_authorities_stated_for_it(#[case] bundle: fn(String, String) -> String, #[case] is_trusted: bool) -> Outcome {
    online(Answers(|_| Some("<ListAllMyBucketsResult><Buckets><Bucket><Name>files</Name></Bucket></Buckets></ListAllMyBucketsResult>".into())), async |_| {
        let own = fs_err::read_to_string(env::var_os("SSL_CERT_FILE").ok_or("the case has no authority")?)?;
        let endpoint = Endpoint { authority: Some(bundle(own, other_authority()?)), ..Endpoint::new("https://store.example", REGION) };
        let listing = async { endpoint.open(KEY)?.configured(|config| config.retry_config(RetryConfig::disabled())).bucket_names().await };
        let listed = listing.await;
        assert_eq!(listed.is_ok(), is_trusted, "{listed:?}");
        Ok(())
    })
}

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
