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
#[case::authority_of_the_platform(|_, _| None, true)]
#[case::authority_of_the_store(|own, _| Some(own), true)]
#[case::next_authority_beside_the_former(|own, other| Some(format!("{other}{own}")), true)]
#[case::another_authority(|_, other| Some(other), false)]
#[case::no_certificate(|_, _| Some(String::new()), false)]
#[case::broken_certificate(|_, _| Some("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".to_owned()), false)]
fn a_store_is_trusted_by_the_authorities_stated_for_it(#[case] bundle: fn(String, String) -> Option<String>, #[case] is_trusted: bool) -> Outcome {
    online(Answers(|_| Some("<ListAllMyBucketsResult><Buckets><Bucket><Name>files</Name></Bucket></Buckets></ListAllMyBucketsResult>".into())), async |_| {
        let own = fs_err::read_to_string(env::var_os("SSL_CERT_FILE").ok_or("the case has no authority")?)?;
        let endpoint = Endpoint { authority: bundle(own, other_authority()?), ..Endpoint::new("https://store.example", REGION) };
        let storage = endpoint.open(KEY).configured(|config| config.retry_config(RetryConfig::disabled()));
        let listed = storage.bucket_names().await;
        assert_eq!(listed.is_ok(), is_trusted, "{listed:?}");
        Ok(())
    })
}
