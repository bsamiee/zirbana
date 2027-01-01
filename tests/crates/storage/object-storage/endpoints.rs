use std::env;

use aws_sdk_s3::config::retry::RetryConfig;
use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair};
use rstest::rstest;
use zirbana_accounts_tests::{Answers, Outcome, online};
use zirbana_object_storage::{Endpoint, REGION};

use crate::KEY;

// --- [FIXTURES] ------------------------------------------------------------------------

fn other_authority() -> Result<String, rcgen::Error> {
    let mut authority = CertificateParams::default();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    Ok(authority.self_signed(&KeyPair::generate()?)?.pem())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::next_authority_beside_the_former(|own: String, other: String| format!("{other}{own}"), true)]
#[case::another_authority(|_: String, other: String| other, false)]
#[case::no_certificate(|_: String, _: String| String::new(), false)]
#[case::broken_certificate(|_: String, _: String| "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_owned(), false)]
fn a_store_is_trusted_by_the_authorities_stated_for_it(#[case] bundle: fn(String, String) -> String, #[case] is_trusted: bool) -> Outcome {
    online(Answers(|_| Some("<ListAllMyBucketsResult><Buckets></Buckets></ListAllMyBucketsResult>".into())), async |_| {
        let public = fs_err::read_to_string(env::var_os("SSL_CERT_FILE").ok_or("the case has no authority")?)?;
        let endpoint = Endpoint { authority: Some(bundle(public, other_authority()?)), ..Endpoint::new("https://store.example", REGION) };
        let listing = async { endpoint.open(KEY)?.configured(|config| config.retry_config(RetryConfig::disabled())).bucket_names().await };
        let listed = listing.await;
        assert_eq!(listed.is_ok(), is_trusted, "stated authorities replace the public ones: {listed:?}");
        Ok(())
    })
}
