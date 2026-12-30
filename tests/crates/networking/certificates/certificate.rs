use core::{assert_matches, error::Error, iter};
use std::collections::BTreeSet;

use jiff::Timestamp;
use rcgen::{CertificateParams, KeyPair, SignatureAlgorithm, date_time_ymd};
use rstest::rstest;
use rustls_pki_types::ServerName;
use secrecy::ExposeSecret;
use webpki::EndEntityCert;
use zirbana_certificates::{Certificate, CertificateError, Domain, SubjectName};

// --- [FIXTURES] ------------------------------------------------------------------------

fn issue(names: &[&str], key: &KeyPair, (year, month, day): (i32, u8, u8)) -> Result<rcgen::Certificate, rcgen::Error> {
    let mut contents = CertificateParams::new(names.iter().copied().map(str::to_owned).collect::<Vec<_>>())?;
    (contents.not_before, contents.not_after) = (date_time_ymd(2026, 1, 1), date_time_ymd(year, month, day));
    contents.self_signed(key)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn a_name_is_answered_exactly_when_a_client_accepts_the_certificate_for_it(
    #[values("API.Example.com", "*.example.com", "example.com", "192.0.2.7", "2001:db8::7")] own: &str,
    #[values("api.example.com", "api.EXAMPLE.com.", "example.com", "v1.api.example.com", "192.0.2.7", "192.0.2.8", "2001:DB8:0::7")] name: &str,
) -> Result<(), Box<dyn Error>> {
    let key = KeyPair::generate()?;
    let issued = issue(&[own], &key, (2027, 1, 1))?;
    let certificate = [issued.pem(), key.serialize_pem()].concat().parse::<Certificate>()?;
    let accepted = EndEntityCert::try_from(issued.der())?.verify_is_valid_for_subject_name(&ServerName::try_from(name)?).is_ok();
    assert_eq!(certificate.answers_for(&name.parse()?), accepted, "{name} from {own}");
    Ok(())
}

#[rstest]
#[case::wildcard_from_itself("*.example.com", "*.EXAMPLE.com", true)]
#[case::wildcard_from_a_name_below_it("www.example.com", "*.example.com", false)]
#[case::wildcard_one_label_deeper("*.example.com", "*.api.example.com", false)]
#[case::international_name("*.bücher.example", "shop.xn--bcher-kva.example", true)]
fn a_domain_covers_what_one_label_in_place_of_its_wildcard_gives(#[case] own: Domain, #[case] name: Domain, #[case] want: bool) {
    assert_eq!(own.covers(&name), want, "{name} from {own}");
}

#[rstest]
#[case::address("192.0.2.7")]
#[case::empty_label("api..example.com")]
#[case::wildcard_of_a_top_level_domain("*.com")]
#[case::wildcard_inside("api.*.example.com")]
#[case::partial_wildcard("a*.example.com")]
#[case::second_dot_at_the_end("*.com..")]
#[case::port("example.com:443")]
fn a_text_no_client_accepts_as_a_domain_is_refused(#[case] text: &str) {
    assert_matches!(text.parse::<Domain>(), Err(_), "{text}");
}

#[rstest]
#[case::ecdsa(&rcgen::PKCS_ECDSA_P256_SHA256)]
#[case::rsa(&rcgen::PKCS_RSA_SHA256)]
fn a_stored_certificate_keeps_its_chain_and_a_key_that_signs_for_it(#[case] algorithm: &'static SignatureAlgorithm) -> Result<(), Box<dyn Error>> {
    let (key, authority) = (KeyPair::generate_for(algorithm)?, KeyPair::generate()?);
    let (leaf, issuer) = (issue(&["example.com", "192.0.2.7"], &key, (2027, 1, 1))?, issue(&["authority.example"], &authority, (2030, 1, 1))?);
    let text = ["subject=example.com\n", &key.serialize_pem(), &leaf.pem(), &issuer.pem()].concat();

    let stored = serde_json::to_string(&text.parse::<Certificate>()?)?;
    let certificate = serde_path_to_error::deserialize::<_, Certificate>(&mut serde_json::Deserializer::from_str(&stored))?;
    let names = ["example.com", "192.0.2.7"].map(str::parse::<SubjectName>).into_iter().collect::<Result<BTreeSet<_>, _>>()?;
    let [issued, expires] = ["2026-01-01T00:00:00Z", "2027-01-01T00:00:00Z"].map(str::parse::<Timestamp>);
    assert_eq!((certificate.names, certificate.validity), (names, issued?..=expires?));
    assert_eq!(certificate.chain, iter::chain([leaf.pem()], [issuer.pem()]).collect::<String>());
    assert_eq!(KeyPair::from_pem(certificate.key.expose_secret())?.public_key_raw(), key.public_key_raw());
    Ok(())
}

#[test]
fn a_certificate_without_its_own_key_is_refused() -> Result<(), Box<dyn Error>> {
    let (key, other) = (KeyPair::generate()?, KeyPair::generate()?);
    let certificate = issue(&["example.com"], &key, (2027, 1, 1))?.pem();
    let parsed = |keys: &[&KeyPair]| iter::chain([certificate.clone()], keys.iter().map(|key| key.serialize_pem())).collect::<String>().parse::<Certificate>();
    assert_matches!(parsed(&[&other]), Err(CertificateError::ForeignKey));
    assert_matches!(parsed(&[]), Err(CertificateError::Keys { count: 0 }));
    assert_matches!(parsed(&[&key, &other]), Err(CertificateError::Keys { count: 2 }));
    assert_matches!(key.serialize_pem().parse::<Certificate>(), Err(CertificateError::NoCertificate));
    Ok(())
}

#[test]
fn a_certificate_without_an_end_lasts_as_long_as_time_is_counted() -> Result<(), Box<dyn Error>> {
    let key = KeyPair::generate()?;
    let certificate = [issue(&["example.com"], &key, (9999, 12, 31))?.pem(), key.serialize_pem()].concat().parse::<Certificate>()?;
    assert!(certificate.validity.contains(&"9999-12-30T00:00:00Z".parse()?), "{:?}", certificate.validity);
    Ok(())
}
