use core::{assert_matches, error::Error, time::Duration};

use jiff::{Span, Timestamp};
use nonempty_collections::{NEBTreeSet, nebts};
use rcgen::{CertificateParams, DistinguishedName, DnType, Issuer, KeyPair};
use rstest::rstest;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};
use secrecy::ExposeSecret;
use webpki::{ALL_VERIFICATION_ALGS, EndEntityCert, KeyUsage, anchor_from_trusted_cert};
use x509_cert::der::Decode;
use zirbana_certificates::{Authority, AuthorityError, Certificate, Domain, Scope, SubjectName, Trust};

// --- [FIXTURES] ------------------------------------------------------------------------

const DATABASE: &str = "db.shop.internal";

fn now() -> Result<Timestamp, jiff::Error> { "2027-01-01T00:00:00Z".parse() }

fn authority() -> Result<Authority, Box<dyn Error>> { authority_for("shop.internal", 1000) }

fn authority_for(domain: &str, hours: i32) -> Result<Authority, Box<dyn Error>> {
    let scope = nebts![Scope::from(domain.parse::<Domain>()?), Scope::Range("10.77.0.0/24".parse()?)];
    Ok(Authority::new("shop/production", scope, &(now()?..=now()? + Span::new().hours(hours)))?)
}

fn names(name: &str) -> Result<NEBTreeSet<SubjectName>, Box<dyn Error>> { Ok(nebts![name.parse()?]) }

fn issue(trust: &Trust, name: &str) -> Result<Certificate, Box<dyn Error>> { Ok(trust.issue(&names(name)?, &(now()?..=now()? + Span::new().hours(90)))?) }

fn accepts(bundle: &str, certificate: &Certificate, name: &str, at: Timestamp) -> Result<bool, Box<dyn Error>> {
    let roots = CertificateDer::pem_slice_iter(bundle.as_bytes()).collect::<Result<Vec<_>, _>>()?;
    let anchors = roots.iter().map(anchor_from_trusted_cert).collect::<Result<Vec<_>, _>>()?;
    let at = UnixTime::since_unix_epoch(at.duration_since(Timestamp::UNIX_EPOCH).unsigned_abs());
    let leaf = EndEntityCert::try_from(&certificate.leaf)?;
    let is_trusted = leaf.verify_for_usage(ALL_VERIFICATION_ALGS, &anchors, &[], at, KeyUsage::server_auth(), None, None).is_ok();
    Ok(is_trusted && leaf.verify_is_valid_for_subject_name(&ServerName::try_from(name)?).is_ok())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::name(DATABASE)]
#[case::address("10.77.0.4")]
fn a_client_with_the_bundle_accepts_what_the_authority_issued_until_it_ends(#[case] name: &str) -> Result<(), Box<dyn Error>> {
    let trust = Trust::Settled(authority()?);
    let certificate = issue(&trust, name)?;
    let end = now()? + Span::new().hours(90);
    let within = [now()?, end - Duration::from_secs(1), end + Duration::from_secs(1)].map(|at| accepts(&trust.bundle(), &certificate, name, at));
    let [first, last, after] = within;
    assert_eq!((first?, last?, after?), (true, true, false), "{name}");
    assert!(!accepts(&Trust::Settled(authority()?).bundle(), &certificate, name, now()?)?, "another authority of the same name");
    Ok(())
}

#[test]
fn a_certificate_has_a_subject_for_linux_and_no_common_name_that_openssl_takes_for_a_host() -> Result<(), Box<dyn Error>> {
    let certificate = issue(&Trust::Settled(authority()?), "10.77.0.4")?;
    let subject = x509_cert::Certificate::from_der(&certificate.leaf)?.tbs_certificate().subject().to_string();
    assert_matches!(subject.strip_prefix("O=shop/production "), Some(digest) if digest.len() == 16, "{subject}");
    Ok(())
}

#[rstest]
#[case::another_domain("example.com")]
#[case::domain_with_the_same_end("backshop.internal")]
#[case::address_beside_the_range("10.77.1.4")]
fn a_name_outside_the_scope_gets_no_certificate(#[case] name: &str) -> Result<(), Box<dyn Error>> {
    let refused = authority()?.issue(&names(name)?, &(now()?..=now()? + Span::new().hours(90)));
    assert_matches!(refused, Err(AuthorityError::OutOfScope { name: refused, .. }) if refused == name.parse()?);
    Ok(())
}

#[rstest]
#[case::name("www.shop.internal")]
#[case::deeper_name("a.b.shop.internal")]
#[case::address("10.77.0.4")]
fn a_wildcard_in_the_scope_stands_for_its_whole_domain(#[case] name: &str) -> Result<(), Box<dyn Error>> {
    let trust = Trust::Settled(authority_for("*.shop.internal", 1000)?);
    assert!(accepts(&trust.bundle(), &issue(&trust, name)?, name, now()?)?);
    assert!(!trust.needs_next(&nebts![Scope::from("*.shop.internal".parse::<Domain>()?), Scope::from("shop.internal".parse::<Domain>()?)], now()?));
    Ok(())
}

#[test]
fn a_folder_of_authorities_has_the_name_under_which_openssl_looks_for_the_subject() -> Result<(), Box<dyn Error>> {
    let mut stored = serde_json::to_value(authority()?)?;
    *stored.pointer_mut("/name").ok_or("a stored authority holds its name")? = "Shop/production  ABCDEF0123456789".into();
    let trust = Trust::Settled(serde_path_to_error::deserialize(stored)?);
    assert_eq!(trust.directory()?.into_iter().collect::<Vec<_>>(), [("ee4311b7.0".to_owned(), trust.bundle().as_str())], "`openssl x509 -subject_hash` of a certificate for that name");
    Ok(())
}

#[test]
fn an_authority_that_ended_issues_nothing_and_its_successor_does() -> Result<(), Box<dyn Error>> {
    let ended = now()? + Span::new().hours(1001);
    let validity = ended..=ended + Span::new().hours(90);
    let refused = authority()?.issue(&names(DATABASE)?, &validity);
    assert_matches!(refused, Err(AuthorityError::Expired { end, .. }) if end < ended);
    let trust = Trust::Settled(authority()?);
    assert_eq!([trust.permits(&names(DATABASE)?, now()?), trust.permits(&names(DATABASE)?, ended)], [true, false]);
    let trust = trust.introduce(authority_for("shop.internal", 3000)?).map_err(|_| "a settled authority takes a next one")?;
    assert!(accepts(&trust.bundle(), &trust.issue(&names(DATABASE)?, &validity)?, DATABASE, ended)?);
    Ok(())
}

#[test]
fn a_scope_of_addresses_permits_no_domain_with_a_stolen_key() -> Result<(), Box<dyn Error>> {
    let (validity, key) = (now()?..=now()? + Span::new().hours(90), KeyPair::generate()?);
    let authority = Authority::new("shop/production", Scope::private(), &validity)?;
    let stored = serde_json::to_value(&authority)?;
    let stolen = stored.pointer("/certificate").and_then(serde_json::Value::as_str).ok_or("a stored authority holds its key")?.parse::<Certificate>()?;
    let mut issuer = CertificateParams::default();
    issuer.distinguished_name = DistinguishedName::new();
    issuer.distinguished_name.push(DnType::CommonName, stored.pointer("/name").and_then(serde_json::Value::as_str).ok_or("a stored authority holds its name")?);
    let issuer = Issuer::new(issuer, KeyPair::from_pem(stolen.key.expose_secret())?);
    let forged = |name: &str| Ok::<_, Box<dyn Error>>([CertificateParams::new([name.to_owned()])?.signed_by(&key, &issuer)?.pem(), key.serialize_pem()].concat().parse::<Certificate>()?);
    let accepted = ["10.77.0.4", "example.com", "203.0.113.4"].map(|name| accepts(authority.certificate(), &forged(name)?, name, now()?));
    let [private, domain, public] = accepted;
    assert_eq!([private?, domain?, public?], [true, false, false]);
    Ok(())
}

#[test]
fn clients_and_servers_change_to_the_next_authority_in_any_order() -> Result<(), Box<dyn Error>> {
    let settled = Trust::Settled(authority()?);
    let introducing = settled.clone().introduce(authority()?).map_err(|_| "a settled authority takes a next one")?;
    let retiring = introducing.clone().advance();
    let phases = [settled, introducing, retiring.clone(), retiring.advance()];
    for [before, after] in phases.array_windows() {
        for (client, server) in [(before, after), (after, before)] {
            assert!(accepts(&client.bundle(), &issue(server, DATABASE)?, DATABASE, now()?)?, "client of {client:?} at a server of {server:?}");
        }
    }
    Ok(())
}

#[test]
fn a_name_new_to_the_scope_is_answered_while_the_next_authority_is_introduced() -> Result<(), Box<dyn Error>> {
    let wider = nebts![Scope::from("shop.internal".parse::<Domain>()?), Scope::from("mail.internal".parse::<Domain>()?), Scope::Range("10.77.0.0/24".parse()?)];
    let settled = Trust::Settled(authority()?);
    assert_eq!([settled.needs_next(&wider, now()?), settled.needs_next(&nebts![Scope::from("db.shop.internal".parse::<Domain>()?)], now()?)], [true, false]);
    let next = Authority::new("shop/production", wider, &(now()?..=now()? + Span::new().hours(1000)))?;
    let trust = settled.introduce(next).map_err(|_| "a settled authority takes a next one")?;
    for name in ["mail.internal", DATABASE] {
        assert!(accepts(&trust.bundle(), &issue(&trust, name)?, name, now()?)?, "{name}");
    }
    Ok(())
}

#[test]
fn a_certificate_is_renewed_for_a_new_name_a_new_authority_or_its_age() -> Result<(), Box<dyn Error>> {
    let trust = Trust::Settled(authority()?);
    let (certificate, database) = (issue(&trust, DATABASE)?, names(DATABASE)?);
    let next = trust.clone().introduce(authority()?).map_err(|_| "a settled authority takes a next one")?.advance();
    let current = [
        trust.is_current(&certificate, &database, now()?),
        trust.is_current(&certificate, &names("10.77.0.4")?, now()?),
        next.is_current(&certificate, &database, now()?),
        trust.is_current(&certificate, &database, now()? + Span::new().hours(61)),
    ];
    assert_eq!(current, [true, false, false, false], "the same, another name, another authority, past two thirds");
    Ok(())
}

#[test]
fn a_stored_trust_issues_for_the_clients_it_had() -> Result<(), Box<dyn Error>> {
    let trust = Trust::Settled(authority()?);
    let stored = serde_json::to_string(&trust)?;
    let restored = serde_path_to_error::deserialize::<_, Trust>(&mut serde_json::Deserializer::from_str(&stored))?;
    assert!(accepts(&trust.bundle(), &issue(&restored, DATABASE)?, DATABASE, now()?)?);
    Ok(())
}
