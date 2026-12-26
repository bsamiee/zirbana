use core::error::Error;
use std::collections::BTreeMap;

use jiff::Timestamp;
use rcgen::{CertificateParams, DnType, KeyPair, date_time_ymd};
use rstest::rstest;
use rustls_pki_types::{ServerName, UnixTime};
use serde_json::{Value, json};
use webpki::{ALL_VERIFICATION_ALGS, EndEntityCert, KeyUsage, anchor_from_trusted_cert};
use zirbana_reverse_proxy::traefik::certificates::CertificateMetadata;

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Leaf<'text> {
    common_name: &'text str = "",
    sans: &'text [&'text str],
    from: i32 = 2026,
    until: i32 = 2027,
}

impl Leaf<'_> {
    fn client_accepts(self, host: &str, now: Timestamp) -> Result<bool, Box<dyn Error>> {
        let Ok(server) = ServerName::try_from(host) else { return Ok(false) };
        let mut params = CertificateParams::new(self.sans.iter().copied().map(str::to_owned).collect::<Vec<_>>())?;
        params.distinguished_name.push(DnType::CommonName, self.common_name);
        [params.not_before, params.not_after] = [self.from, self.until].map(|year| date_time_ymd(year, 1, 1));
        let certificate = params.self_signed(&KeyPair::generate()?)?;
        let leaf = EndEntityCert::try_from(certificate.der())?;
        let anchors = [anchor_from_trusted_cert(certificate.der())?];
        let at = UnixTime::since_unix_epoch(now.duration_since(Timestamp::UNIX_EPOCH).try_into()?);
        let chain = leaf.verify_for_usage(ALL_VERIFICATION_ALGS, &anchors, &[], at, KeyUsage::server_auth(), None, None);
        match chain.and_then(|_| leaf.verify_is_valid_for_subject_name(&server)) {
            Ok(()) => Ok(true),
            Err(webpki::Error::CertExpired { .. } | webpki::Error::CertNotValidYet { .. } | webpki::Error::CertNotValidForName(_)) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}

fn cover<'text>(leaves: impl IntoIterator<Item = (&'text str, Leaf<'text>)>, hosts: &[&str], now: Timestamp) -> Result<Option<BTreeMap<String, String>>, Box<dyn Error>> {
    let rows = leaves.into_iter().map(|(name, leaf)| {
        let [from, until] = [leaf.from, leaf.until].map(|year| format!("{year}-01-01T00:00:00Z"));
        json!({ "name": name, "commonName": leaf.common_name, "sans": leaf.sans, "notBefore": from, "notAfter": until })
    });
    let certificates: Vec<CertificateMetadata> = serde_path_to_error::deserialize(rows.collect::<Value>())?;
    Ok(CertificateMetadata::covering(&certificates, hosts.iter().copied(), now))
}

fn covered<const HOSTS: usize>(hosts: [(&str, &str); HOSTS]) -> BTreeMap<String, String> { hosts.map(|(host, name)| (host.to_owned(), name.to_owned())).into() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
fn a_host_is_covered_exactly_when_a_client_accepts_the_leaf_for_it(
    #[values("API.Example.COM", "*.Example.COM", "example.com", "a*.example.com", "api.*.com")] name: &str,
    #[values("API.example.com", "example.com", "v1.api.example.com", ".example.com", "*.example.com")] host: &str,
) -> Result<(), Box<dyn Error>> {
    let (leaf, now) = (Leaf { sans: &[name], .. }, "2026-05-01T00:00:00Z".parse()?);
    let want = leaf.client_accepts(host, now)?.then(|| covered([(host, "leaf")]));
    assert_eq!(cover([("leaf", leaf)], &[host], now)?, want, "{host} from {name}");
    Ok(())
}

#[rstest]
#[case::exact_name_over_a_wildcard("api.example.com", &["api.example.com"], &["*.example.com"])]
#[case::wildcard_above_an_exact_name("api.two.test", &["*.two.test"], &["*.a.test", "api.two.test"])]
#[case::common_name_differing_in_case("api.nine.test", &["API.nine.test"], &["api.nine.test"], "api.nine.test")]
#[case::common_name_absent_from_sans("legacy.one.test", &["other.one.test"], &["*.one.test"], "legacy.one.test")]
#[case::wildcard_with_a_trailing_dot("api.eight.test", &["*.eight.test."], &["*.eight.test"])]
#[case::wildcard_over_a_top_level_domain("example.com", &["*.com"], &["*.b.test", "example.com"])]
fn the_leaf_traefik_serves_decides_even_beside_one_a_client_would_accept(
    #[case] host: &str,
    #[case] served: &[&str],
    #[case] unused: &[&str],
    #[case(default(""))] common_name: &str,
    #[values("2025-12-31T23:59:59Z", "2026-01-01T00:00:00Z", "2027-01-01T00:00:00Z", "2027-01-01T00:00:01Z")] now: Timestamp,
) -> Result<(), Box<dyn Error>> {
    let [served, unused] = [Leaf { common_name, sans: served, .. }, Leaf { sans: unused, from: 2025, until: 2028, .. }];
    let want = served.client_accepts(host, now)?.then(|| covered([(host, "served")]));
    let [forward, reverse] = [[("served", served), ("unused", unused)], [("unused", unused), ("served", served)]].map(|leaves| cover(leaves, &[host], now));
    assert_eq!((unused.client_accepts(host, now)?, forward?, reverse?), (true, want.clone(), want), "{host} from {served:?} over {unused:?} at {now}");
    Ok(())
}

#[test]
fn a_custom_fallback_with_the_names_of_the_served_leaf_leaves_its_fingerprint_unknown() -> Result<(), Box<dyn Error>> {
    let (host, now) = ("api.example.com", "2026-05-01T00:00:00Z".parse()?);
    let leaves = [
        ("wildcard", Leaf { sans: &["*.example.com"], .. }),
        ("dynamic", Leaf { sans: &["WWW.example.com", "api.example.com"], .. }),
        ("fallback", Leaf { common_name: "api.example.com", sans: &["api.example.com", "www.example.com"], .. }),
    ];
    assert_eq!((cover(leaves.into_iter().take(2), &[host], now)?, cover(leaves, &[host], now)?), (Some(covered([(host, "dynamic")])), None), "{host} without and with the fallback of {leaves:?}");
    Ok(())
}

#[rstest]
#[case::each_from_its_own_leaf(&["example.com", "API.example.com"], covered([("example.com", "apex"), ("API.example.com", "api")]))]
#[case::one_without_a_leaf(&["example.com", "missing.example.org"])]
fn hosts_are_covered_together_or_not_at_all(#[case] hosts: &[&str], #[case(opt)] want: Option<BTreeMap<String, String>>) -> Result<(), Box<dyn Error>> {
    let leaves = [("apex", Leaf { sans: &["example.com"], .. }), ("api", Leaf { sans: &["api.example.com"], .. })];
    assert_eq!(cover(leaves, hosts, "2026-05-01T00:00:00Z".parse()?)?, want, "{hosts:?}");
    Ok(())
}
