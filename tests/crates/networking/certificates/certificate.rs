use core::{assert_matches, error::Error};
use std::{collections::BTreeSet, io::ErrorKind};

use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{NEBTreeSet, nebts};
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256, date_time_ymd};
use rstest::rstest;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use secrecy::ExposeSecret;
use webpki::{ALL_VERIFICATION_ALGS, EndEntityCert, KeyUsage, anchor_from_trusted_cert};
use x509_cert::der::Decode;
use zirbana_certificates::{Authority, AuthorityError, Certificate, CertificateError, Domain, InvalidName, Scope, SubjectName, Trust};

// --- [VALUES] --------------------------------------------------------------------------

const HOUR: SignedDuration = SignedDuration::from_hours(1);

// --- [OPERATIONS] ----------------------------------------------------------------------

fn accepts(bundle: &str, certificate: &Certificate, name: &str, at: Timestamp) -> Result<bool, Box<dyn Error>> {
    let roots = CertificateDer::pem_slice_iter(bundle.as_bytes()).collect::<Result<Vec<_>, _>>()?;
    let anchors = roots.iter().map(anchor_from_trusted_cert).collect::<Result<Vec<_>, _>>()?;
    let at = UnixTime::since_unix_epoch(at.duration_since(Timestamp::UNIX_EPOCH).unsigned_abs());
    let leaf = EndEntityCert::try_from(&certificate.leaf)?;
    let is_trusted = leaf.verify_for_usage(ALL_VERIFICATION_ALGS, &anchors, &[], at, KeyUsage::server_auth(), None, None).is_ok();
    Ok(is_trusted && leaf.verify_is_valid_for_subject_name(&ServerName::try_from(name)?).is_ok())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn start() -> Result<Timestamp, jiff::Error> { "2027-01-01T00:00:00Z".parse() }

fn self_signed(name: &str, key: &KeyPair, (year, month, day): (i32, u8, u8)) -> Result<rcgen::Certificate, rcgen::Error> {
    let mut contents = CertificateParams::new([name.to_owned()])?;
    (contents.not_before, contents.not_after) = (date_time_ymd(2026, 1, 1), date_time_ymd(year, month, day));
    contents.self_signed(key)
}

fn scope(parts: &[&str]) -> Result<NEBTreeSet<Scope>, Box<dyn Error>> {
    let parts = parts.iter().map(|part| part.parse().map(Scope::Range).or_else(|_| part.parse().map(Scope::Domain))).collect::<Result<BTreeSet<_>, InvalidName>>()?;
    NEBTreeSet::try_from_set(parts).ok_or_else(|| "a scope has a part".into())
}

fn authority(parts: &[&str], hours: i32) -> Result<Authority, Box<dyn Error>> { Ok(Authority::new("shop/production", scope(parts)?, &(start()?..=start()? + HOUR * hours))?) }

fn stolen(authority: &Authority, names: &NEBTreeSet<SubjectName>) -> Result<Authority, Box<dyn Error>> {
    let mut stored = serde_json::to_value(authority)?;
    *stored.pointer_mut("/scope").ok_or("a stored authority has its scope")? = serde_json::to_value(names.iter().map(Scope::from).collect::<Vec<_>>())?;
    Ok(serde_path_to_error::deserialize(stored)?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [READING]

#[rstest]
fn a_name_is_answered_exactly_when_a_client_accepts_the_certificate_for_it(
    #[values("API.Example.com", "*.example.com", "example.com", "192.0.2.7", "2001:db8::7")] own: &str,
    #[values("api.example.com", "api.EXAMPLE.com.", "example.com", "v1.api.example.com", "192.0.2.7", "192.0.2.8", "2001:DB8:0::7")] name: &str,
) -> Result<(), Box<dyn Error>> {
    let key = KeyPair::generate()?;
    let issued = self_signed(own, &key, (2027, 1, 1))?;
    let certificate = [issued.pem(), key.serialize_pem()].concat().parse::<Certificate>()?;
    let accepted = EndEntityCert::try_from(issued.der())?.verify_is_valid_for_subject_name(&ServerName::try_from(name)?).is_ok();
    assert_eq!(certificate.answers_for(&name.parse()?), accepted, "{name} from {own}");
    Ok(())
}

#[rstest]
#[case::the_same_one_in_another_spelling("*.bücher.example", "*.XN--Bcher-kva.example.", true)]
#[case::one_a_label_deeper("*.example.com", "*.api.example.com", false)]
#[case::one_beside_a_single_name("www.example.com", "*.example.com", false)]
fn a_domain_covers_a_wildcard(#[case] own: Domain, #[case] wildcard: Domain, #[case] want: bool) {
    assert_eq!(own.covers(&wildcard), want, "{wildcard} from {own}");
}

#[rstest]
fn a_text_no_client_accepts_as_a_domain_is_refused(#[values("192.0.2.7", "api..example.com", "*.com", "api.*.example.com", "*.com..", "example.com:443")] text: &str) {
    assert_matches!(text.parse::<Domain>(), Err(_), "{text}");
}

#[test]
fn a_certificate_is_read_with_its_whole_chain_and_the_one_key_that_signs_for_it() -> Result<(), Box<dyn Error>> {
    let (key, other) = (KeyPair::generate_for(&PKCS_RSA_SHA256)?, KeyPair::generate()?);
    let [leaf, issuer] = [self_signed("example.com", &key, (9999, 12, 31))?, self_signed("authority.example", &other, (2030, 1, 1))?].map(|issued| issued.pem());
    let [own, foreign] = [&key, &other].map(KeyPair::serialize_pem);
    let certificate = ["subject=example.com\n", &own, &leaf, &issuer].concat().parse::<Certificate>()?;
    assert_eq!((certificate.chain, certificate.validity), ([leaf.as_str(), &issuer].concat(), "2026-01-01T00:00:00Z".parse()?..=Timestamp::MAX), "a certificate without an end");
    assert_eq!(KeyPair::from_pem(certificate.key.expose_secret())?.public_key_raw(), key.public_key_raw());

    let read = |parts: &[&str]| parts.concat().parse::<Certificate>();
    assert_matches!(read(&[&leaf, &foreign]), Err(CertificateError::ForeignKey));
    assert_matches!(read(&[&leaf]), Err(CertificateError::Keys { count: 0 }));
    assert_matches!(read(&[&leaf, &own, &foreign]), Err(CertificateError::Keys { count: 2 }));
    assert_matches!(read(&[&own]), Err(CertificateError::NoCertificate));
    Ok(())
}

// --- [ISSUANCE]

#[rstest]
#[case::for_the_same_names(&["shop.internal", "10.77.0.0/24"], &["shop.internal", "10.77.0.0/24"])]
#[case::for_more_names(&["shop.internal", "10.77.0.0/24"], &["shop.internal", "mail.internal", "10.77.0.0/16"])]
#[case::for_a_wildcard_after_addresses(&["10.77.0.0/24"], &["*.shop.internal"])]
fn clients_and_servers_follow_the_next_authority_in_any_order_and_accept_the_names_in_scope_alone(
    #[case] former: &[&str],
    #[case] next: &[&str],
    #[values("shop.internal", "db.shop.internal", "a.b.shop.internal", "backshop.internal", "mail.internal", "10.77.0.4", "10.77.1.4", "203.0.113.4")] name: &str,
    #[values(0, 1_001)] hours: i32,
) -> Result<(), Box<dyn Error>> {
    let (start, names) = (start()?, nebts![name.parse::<SubjectName>()?]);
    let is_in_scope = |authority: &Authority| accepts(authority.certificate(), &stolen(authority, &names)?.issue(&names, &(start..=start + HOUR))?, name, start);
    let (former, next, validity) = (authority(former, 1_000)?, authority(next, 3_000)?, start + HOUR * hours..=start + HOUR * (hours + 90));
    let permitted @ [by_former, by_next] = [hours < 1_000 && is_in_scope(&former)?, is_in_scope(&next)?];

    let trust = Trust { current: former, .. };
    let introducing = trust.clone().introduce(next);
    let retiring = introducing.clone().advance();
    let phases = [trust, introducing, retiring.clone(), retiring.advance()];
    for (server, is_permitted) in [by_former, by_former || by_next, by_next, by_next].into_iter().enumerate() {
        let issued = phases[server].issue(&names, &validity);
        let answered = (phases[server].permits(&names, *validity.start()), issued.as_ref().map(drop).map_err(AuthorityError::kind));
        assert_eq!(answered, (is_permitted, is_permitted.ok_or(ErrorKind::InvalidInput)), "{name} in phase {server}");
        let Ok(certificate) = issued else { continue };
        let followers = phases.iter().enumerate().filter(|(client, _)| *client == server || permitted == [true; 2] && client.abs_diff(server) == 1);
        for (client, trust) in followers {
            let end = *certificate.validity.end();
            let accepted = [*validity.start(), end - SignedDuration::from_secs(1), end + SignedDuration::from_secs(1)].try_map(|at| accepts(&trust.bundle(), &certificate, name, at))?;
            assert_eq!(accepted, [true, true, false], "a client in phase {client} at a server in phase {server}, from the start of {name} until after its end");
        }
    }
    Ok(())
}

#[test]
fn a_new_name_another_authority_and_age_replace_a_certificate_and_a_wider_scope_or_age_an_authority() -> Result<(), Box<dyn Error>> {
    let (start, parts) = (start()?, ["*.shop.internal", "10.77.0.0/24"]);
    let [database, address] = ["db.shop.internal", "10.77.0.4"].try_map(|name| name.parse().map(NEBTreeSet::<SubjectName>::new))?;
    let trust = Trust { current: authority(&parts, 1_000)?, .. };
    let next = trust.clone().introduce(authority(&parts, 1_000)?).advance();
    let certificate = trust.issue(&database, &(start..=start + HOUR * 90))?;
    let current =
        [(&trust, &database, 59), (&trust, &database, 61), (&trust, &address, 0), (&next, &database, 0)].map(|(trust, names, hours)| trust.is_current(&certificate, names, start + HOUR * hours));
    assert_eq!(current, [true, false, false, false], "before and after two thirds of its life, for another name and beside another authority");
    let outdated = [(&["shop.internal", "db.shop.internal"], 0), (&["shop.internal", "mail.internal"], 0), (&parts, 667)]
        .try_map(|(parts, hours)| scope(parts).map(|scope| trust.needs_next(&scope, start + HOUR * hours)))?;
    assert_eq!(outdated, [false, true, true], "the same scope, a wider one and two thirds of its life");
    Ok(())
}

#[test]
fn openssl_finds_an_authority_by_its_folder_and_linux_an_owner_in_each_certificate() -> Result<(), Box<dyn Error>> {
    let mut stored = serde_json::to_value(authority(&["10.77.0.0/24"], 90)?)?;
    *stored.pointer_mut("/name").ok_or("a stored authority has its name")? = "Shop/production  ABCDEF0123456789".into();
    let trust = Trust { current: serde_path_to_error::deserialize(stored)?, .. };
    assert_eq!(trust.directory()?.into_iter().collect::<Vec<_>>(), [("ee4311b7.0".to_owned(), trust.bundle().as_str())], "`openssl x509 -subject_hash` of a certificate for that name");
    let certificate = trust.issue(&nebts!["10.77.0.4".parse()?], &(start()?..=start()? + HOUR))?;
    let subject = x509_cert::Certificate::from_der(&certificate.leaf)?.tbs_certificate().subject().to_string();
    assert_eq!(subject, "O=Shop/production  ABCDEF0123456789", "OpenSSL takes a common name for one of the hosts");
    Ok(())
}
