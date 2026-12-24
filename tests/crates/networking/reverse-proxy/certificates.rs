use core::error::Error;
use std::collections::BTreeMap;

use jiff::Timestamp;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DistinguishedName, DnType, IsCa, KeyPair, date_time_ymd};
use rstest::rstest;
use rustls_pki_types::{ServerName, UnixTime};
use serde_json::{Value, json};
use webpki::{ALL_VERIFICATION_ALGS, EndEntityCert, KeyUsage, anchor_from_trusted_cert};
use zirbana_reverse_proxy::traefik::certificates::Certificate;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Leaf {
    common_name: &'static str = "",
    sans: &'static [&'static str],
    from: i32 = 2026,
    until: i32 = 2027,
}

impl Leaf {
    fn client_accepts(self, host: &str, now: Timestamp) -> Result<bool, Box<dyn Error>> {
        let mut issuer = CertificateParams::default();
        issuer.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let authority = CertifiedIssuer::self_signed(issuer, KeyPair::generate()?)?;
        let mut params = CertificateParams::new(self.sans.iter().copied().map(str::to_owned).collect::<Vec<_>>())?;
        params.distinguished_name = DistinguishedName::new();
        (!self.common_name.is_empty()).then(|| params.distinguished_name.push(DnType::CommonName, self.common_name));
        [params.not_before, params.not_after] = [self.from, self.until].map(|year| date_time_ymd(year, 1, 1));
        let certificate = params.signed_by(&KeyPair::generate()?, &authority)?;
        let leaf = EndEntityCert::try_from(certificate.der())?;
        let server = ServerName::try_from(host)?;
        let anchors = [anchor_from_trusted_cert(authority.der())?];
        let at = UnixTime::since_unix_epoch(now.duration_since(Timestamp::UNIX_EPOCH).try_into()?);
        let chain = leaf.verify_for_usage(ALL_VERIFICATION_ALGS, &anchors, &[], at, KeyUsage::server_auth(), None, None);
        match chain.and_then(|_| leaf.verify_is_valid_for_subject_name(&server)) {
            Ok(()) => Ok(true),
            Err(webpki::Error::CertExpired { .. } | webpki::Error::CertNotValidYet { .. } | webpki::Error::CertNotValidForName(_)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

fn listing(leaves: impl IntoIterator<Item = (&'static str, Leaf)>) -> Result<Vec<Certificate>, serde_path_to_error::Error<serde_json::Error>> {
    let rows = leaves.into_iter().map(|(name, leaf)| {
        json!({
            "name": name, "commonName": leaf.common_name, "sans": leaf.sans,
            "notBefore": format!("{}-01-01T00:00:00Z", leaf.from),
            "notAfter": format!("{}-01-01T00:00:00Z", leaf.until)
        })
    });
    serde_path_to_error::deserialize(rows.collect::<Value>())
}

fn covered<'host>(hosts: impl IntoIterator<Item = (&'host str, &'host str)>) -> BTreeMap<String, String> { hosts.into_iter().map(|(host, name)| (host.to_owned(), name.to_owned())).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::exact_name_in_capitals(&["API.Example.COM"], "api.example.com", true)]
#[case::wildcard_in_capitals(&["*.Example.COM"], "API.example.com", true)]
#[case::apex(&["*.example.com"], "example.com", false)]
#[case::two_labels_below(&["*.example.com"], "v1.api.example.com", false)]
#[case::star_beside_letters_or_inside_the_name(&["a*.example.com", "*i.example.com", "a*i.example.com", "api.*.com"], "api.example.com", false)]
fn names_cover_the_hosts_a_tls_client_accepts(#[case] sans: &'static [&'static str], #[case] host: &str, #[case] accepted: bool) -> Result<(), Box<dyn Error>> {
    let leaf = Leaf { sans, .. };
    let now = "2026-05-01T00:00:00Z".parse()?;
    let want = accepted.then(|| covered([(host, "leaf")]));
    assert_eq!((leaf.client_accepts(host, now)?, Certificate::cover(listing([("leaf", leaf)])?, [host], now)), (accepted, want), "{host} from {sans:?}");
    Ok(())
}

#[rstest]
fn text_no_client_can_request_is_uncovered(#[values(".example.com", "*.example.com")] host: &str) -> Result<(), Box<dyn Error>> {
    let wildcard = Leaf { sans: &["*.example.com"], .. };
    let now = "2026-05-01T00:00:00Z".parse()?;
    assert_eq!((ServerName::try_from(host).ok(), Certificate::cover(listing([("star", wildcard)])?, [host], now)), (None, None), "{host} from {wildcard:?}");
    Ok(())
}

#[rstest]
#[case::second_before_start("2025-12-31T23:59:59Z", false)]
#[case::start("2026-01-01T00:00:00Z", true)]
#[case::end("2027-01-01T00:00:00Z", true)]
#[case::second_after_end("2027-01-01T00:00:01Z", false)]
fn dates_of_the_served_exact_leaf_decide_beside_a_current_wildcard(#[case] now: Timestamp, #[case] accepted: bool) -> Result<(), Box<dyn Error>> {
    let host = "api.example.com";
    let exact = Leaf { sans: &["api.example.com"], .. };
    let wildcard = Leaf { sans: &["*.example.com"], from: 2025, until: 2028, .. };
    let clients = [exact.client_accepts(host, now)?, wildcard.client_accepts(host, now)?];
    let got = Certificate::cover(listing([("exact", exact), ("wildcard", wildcard)])?, [host], now);
    assert_eq!((clients, got), ([accepted, true], accepted.then(|| covered([(host, "exact")]))), "{host} at {now}");
    Ok(())
}

#[rstest]
#[case::wildcard_above_an_exact_name("api.two.test", Leaf { sans: &["*.two.test"], .. }, Leaf { sans: &["*.a.test", "api.two.test"], .. }, true)]
#[case::common_name_differing_in_case("api.nine.test", Leaf { common_name: "api.nine.test", sans: &["API.nine.test"], .. }, Leaf { common_name: "api.nine.test", sans: &["api.nine.test"], .. }, true)]
#[case::common_name_absent_from_sans("legacy.one.test", Leaf { common_name: "legacy.one.test", sans: &["other.one.test"], .. }, Leaf { sans: &["*.one.test"], .. }, false)]
#[case::wildcard_with_a_trailing_dot("api.eight.test", Leaf { sans: &["*.eight.test."], .. }, Leaf { sans: &["*.eight.test"], .. }, false)]
#[case::wildcard_over_a_top_level_domain("example.com", Leaf { sans: &["*.com"], .. }, Leaf { sans: &["*.b.test", "example.com"], .. }, false)]
fn leaf_from_a_traefik_handshake_decides_over_a_usable_one(#[case] host: &str, #[case] served: Leaf, #[case] unused: Leaf, #[case] accepted: bool) -> Result<(), Box<dyn Error>> {
    let now = "2026-05-01T00:00:00Z".parse()?;
    let clients = [served.client_accepts(host, now)?, unused.client_accepts(host, now)?];
    let [forward, reverse] = [[("served", served), ("unused", unused)], [("unused", unused), ("served", served)]].map(|leaves| listing(leaves).map(|rows| Certificate::cover(rows, [host], now)));
    let want = accepted.then(|| covered([(host, "served")]));
    assert_eq!((clients, [forward?, reverse?]), ([accepted, true], [want.clone(), want]), "{host} from {served:?} over {unused:?}");
    Ok(())
}

#[rstest]
#[case::both_current(2026)]
#[case::one_not_yet_valid(2027)]
fn custom_fallback_with_the_served_names_leaves_the_fingerprint_unknown(#[case] from: i32) -> Result<(), Box<dyn Error>> {
    let host = "api.example.com";
    let fallback = Leaf { common_name: "api.example.com", sans: &["api.example.com", "www.example.com"], .. };
    let dynamic = Leaf { sans: &["WWW.example.com", "api.example.com"], from, until: 2028, .. };
    let wildcard = Leaf { sans: &["*.example.com"], .. };
    let certificates = listing([("dynamic", dynamic), ("fallback", fallback), ("wildcard", wildcard)])?;
    assert_eq!(Certificate::cover(certificates, [host], "2026-05-01T00:00:00Z".parse()?), None, "{host} from {fallback:?} and {dynamic:?}");
    Ok(())
}

#[rstest]
#[case::every_host(&["example.com", "API.example.com", "www.example.com"], vec![("example.com", "zone"), ("API.example.com", "api"), ("www.example.com", "zone")])]
#[case::one_host_missing(&["api.example.com", "missing.example.org"])]
#[case::no_hosts(&[], vec![])]
fn coverage_requires_every_requested_host(#[case] hosts: &[&str], #[case(opt)] want: Option<Vec<(&str, &str)>>) -> Result<(), Box<dyn Error>> {
    let zone = Leaf { common_name: "example.com", sans: &["*.example.com", "example.com"], .. };
    let certificates = listing([("star", Leaf { sans: &["*.example.com"], .. }), ("api", Leaf { sans: &["api.example.com"], .. }), ("zone", zone)])?;
    assert_eq!(Certificate::cover(certificates, hosts.iter().copied(), "2026-05-01T00:00:00Z".parse()?), want.map(covered), "{hosts:?}");
    Ok(())
}
