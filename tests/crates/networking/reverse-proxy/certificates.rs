use core::{assert_matches, error::Error, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use http::StatusCode;
use jiff::Timestamp;
use rcgen::{CertificateParams, DnType, KeyPair, date_time_ymd};
use rstest::rstest;
use rustls_pki_types::{ServerName, UnixTime};
use secrecy::SecretSlice;
use serde_json::{Value, json};
use webpki::{ALL_VERIFICATION_ALGS, EndEntityCert, KeyUsage, anchor_from_trusted_cert};
use zirbana_reverse_proxy::traefik::{Certificate, CertificateName, Domain, HealthRequest, Host, Proxy, RouteError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Listing {
    certificates: Vec<u8>,
    configuration: Vec<u8>,
}

#[async_trait]
impl Host for Listing {
    async fn read(&self, _: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(None) }
    async fn write(&self, _: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError> { Ok(()) }
    async fn restart_with(&self, _: &BTreeMap<String, SecretSlice<u8>>) -> Result<(), RouteError> { Ok(()) }
    async fn get(&self, url: &str) -> Result<Vec<u8>, RouteError> { Ok(if url.contains("/api/certificates") { &self.certificates } else { &self.configuration }.clone()) }
    async fn check(&self, _: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> { Ok(Vec::new()) }
    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(Vec::new()) }
}

#[derive(Debug, Clone, Copy)]
struct Leaf<'text> {
    common_name: &'text str = "",
    sans: &'text [&'text str],
    from: i32 = 2026,
    until: i32 = 2027,
}

impl Leaf<'_> {
    fn client_accepts(self, host: &str, now: Timestamp) -> Result<bool, Box<dyn Error>> {
        let server = ServerName::try_from(host).map_err(|_| format!("{host} is no server name"))?;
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

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn valid<'text>(leaves: impl IntoIterator<Item = (&'text str, Leaf<'text>)>, hosts: &[&str], now: Timestamp) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let certificates = holding(leaves, &json!({}))?.certificates().await?;
    let served = hosts.iter().map(|host| Ok((host.parse::<Domain>()?, certificates.served(&host.parse()?))));
    let served = served.collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let valid = served.into_iter().filter_map(|(host, certificate)| Some((host, certificate.filter(|certificate| certificate.is_valid(now))?)));
    Ok(valid.map(|(host, certificate)| (host.to_string(), certificate.fingerprint.clone())).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn filed(name: &str, fingerprint: &str) -> Value {
    let marker = json!({ "certificate": { "name": name, "fingerprint": fingerprint } });
    json!({ "loadBalancer": { "servers": [{ "address": marker.to_string() }, { "address": "0".repeat(64) }] } })
}

fn holding<'text>(leaves: impl IntoIterator<Item = (&'text str, Leaf<'text>)>, configuration: &Value) -> Result<Proxy<Listing>, Box<dyn Error>> {
    let rows = leaves.into_iter().map(|(name, leaf)| {
        let [from, until] = [leaf.from, leaf.until].map(|year| format!("{year}-01-01T00:00:00Z"));
        json!({ "name": name, "commonName": leaf.common_name, "sans": leaf.sans, "notBefore": from, "notAfter": until })
    });
    let host = Listing { certificates: serde_json::to_vec(&rows.collect::<Value>())?, configuration: serde_json::to_vec(configuration)? };
    Ok(Proxy { host, directory: "/routes".to_owned(), .. })
}

fn names<const HOSTS: usize>(hosts: [(&str, &str); HOSTS]) -> BTreeMap<String, String> { hosts.map(|(host, name)| (host.to_owned(), name.to_owned())).into() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_host_has_a_certificate_exactly_when_a_client_accepts_the_leaf_for_it(
    #[values("API.Example.COM", "*.Example.COM", "a*.example.com")] name: &str,
    #[values("api.example.com", "example.com", "v1.api.example.com")] host: &str,
) -> Result<(), Box<dyn Error>> {
    let (leaf, now) = (Leaf { sans: &[name], .. }, "2026-05-01T00:00:00Z".parse()?);
    let want = leaf.client_accepts(host, now)?.then_some((host, "leaf"));
    assert_eq!(valid([("leaf", leaf)], &[host], now).await?, want.map_or_default(|host| names([host])), "{host} from {name}");
    Ok(())
}

#[rstest]
#[case::exact_name_over_a_wildcard("api.example.com", &["api.example.com"], &["*.example.com"])]
#[case::wildcard_above_an_exact_name("api.two.test", &["*.two.test"], &["*.a.test", "api.two.test"])]
#[case::common_name_differing_in_case("api.nine.test", &["API.nine.test"], &["api.nine.test"], "api.nine.test")]
#[case::common_name_absent_from_sans("legacy.one.test", &["other.one.test"], &["*.one.test"], "legacy.one.test")]
#[case::wildcard_over_a_top_level_domain("example.com", &["*.com"], &["*.b.test", "example.com"])]
#[tokio::test]
async fn the_leaf_traefik_serves_decides_even_beside_one_a_client_would_accept(
    #[case] host: &str,
    #[case] served: &[&str],
    #[case] unused: &[&str],
    #[case(default(""))] common_name: &str,
) -> Result<(), Box<dyn Error>> {
    let now = "2026-05-01T00:00:00Z".parse()?;
    let [served, unused] = [Leaf { common_name, sans: served, .. }, Leaf { sans: unused, .. }];
    let want = served.client_accepts(host, now)?.then_some((host, "served")).map_or_default(|host| names([host]));
    let forward = valid([("served", served), ("unused", unused)], &[host], now).await?;
    let reverse = valid([("unused", unused), ("served", served)], &[host], now).await?;
    assert_eq!((unused.client_accepts(host, now)?, forward, reverse), (true, want.clone(), want), "{host} from {served:?} over {unused:?}");
    Ok(())
}

#[rstest]
#[case::before_it("2025-12-31T23:59:59Z")]
#[case::from_its_first_second("2026-01-01T00:00:00Z")]
#[case::to_its_last_second("2027-01-01T00:00:00Z")]
#[case::after_it("2027-01-01T00:00:01Z")]
#[tokio::test]
async fn a_leaf_is_valid_for_as_long_as_a_client_accepts_it(#[case] now: Timestamp) -> Result<(), Box<dyn Error>> {
    let (host, leaf) = ("api.example.com", Leaf { sans: &["api.example.com"], .. });
    assert_eq!(!valid([("leaf", leaf)], &[host], now).await?.is_empty(), leaf.client_accepts(host, now)?, "{leaf:?} at {now}");
    Ok(())
}

#[tokio::test]
async fn a_custom_fallback_with_the_names_of_the_served_leaf_leaves_its_fingerprint_unknown() -> Result<(), Box<dyn Error>> {
    let (host, now) = ("api.example.com", "2026-05-01T00:00:00Z".parse()?);
    let leaves = [
        ("wildcard", Leaf { sans: &["*.example.com"], .. }),
        ("dynamic", Leaf { sans: &["WWW.example.com", "api.example.com"], .. }),
        ("fallback", Leaf { common_name: "api.example.com", sans: &["api.example.com", "www.example.com"], .. }),
    ];
    let answers = (valid(leaves.into_iter().take(2), &[host], now).await?, valid(leaves, &[host], now).await?);
    assert_eq!(answers, (names([(host, "dynamic")]), BTreeMap::new()), "{host} without and with the fallback of {leaves:?}");
    Ok(())
}

#[tokio::test]
async fn each_host_is_answered_from_its_own_leaf_and_one_without_a_leaf_is_left_out() -> Result<(), Box<dyn Error>> {
    let leaves = [("apex", Leaf { sans: &["example.com"], .. }), ("api", Leaf { sans: &["api.example.com"], .. }), ("others", Leaf { sans: &["*.example.com"], .. })];
    let hosts = ["example.com", "API.example.com", "*.example.com", "missing.example.org"];
    let want = names([("example.com", "apex"), ("api.example.com", "api"), ("*.example.com", "others")]);
    assert_eq!(valid(leaves, &hosts, "2026-05-01T00:00:00Z".parse()?).await?, want, "{hosts:?}");
    Ok(())
}

#[rstest]
#[case::its_own(&["api.example.com"])]
#[case::a_wildcard(&["*.example.com"])]
#[tokio::test]
async fn nothing_is_ordered_for_a_name_while_a_file_holds_an_ended_certificate_for_it(#[case] sans: &[&str]) -> Result<(), Box<dyn Error>> {
    let configuration = json!({ "routers": { "acme-http@internal": {} }, "udpServices": { "former.certificate@file": filed("former", "former") } });
    let proxy = holding([("former", Leaf { sans, from: 2019, until: 2020, .. })], &configuration)?;
    let (refused, held) = (proxy.certify(&"api.example.com".parse()?, Duration::from_secs(1)).await, BTreeSet::from(["api.example.com".parse()?]));
    assert_matches!(refused, Err(RouteError::Overlapping { names }) if names == held, "{sans:?}");
    Ok(())
}

#[tokio::test]
async fn files_that_are_missing_former_unloaded_or_left_are_what_has_to_change() -> Result<(), Box<dyn Error>> {
    let issue = |host: &str| -> Result<Certificate, Box<dyn Error>> {
        let key = KeyPair::generate()?;
        Ok([CertificateParams::new([host.to_owned()])?.self_signed(&key)?.pem(), key.serialize_pem()].concat().parse()?)
    };
    let [current, renewed, unloaded, missing] = [issue("a.test")?, issue("b.test")?, issue("c.test")?, issue("d.test")?];
    let fingerprints = [("current", current.fingerprint()), ("renewed", "former".to_owned()), ("unloaded", unloaded.fingerprint()), ("left", "left".to_owned()), ("foreign", "foreign".to_owned())];
    let files = fingerprints.iter().map(|(file, fingerprint)| (format!("{file}.certificate@file"), filed(file, fingerprint)));
    let loaded = [(current.fingerprint(), "a.test"), ("former".to_owned(), "b.test"), ("left".to_owned(), "e.test"), ("foreign".to_owned(), "f.test")];
    let leaves = loaded.iter().map(|(fingerprint, host)| (fingerprint.as_str(), Leaf { sans: slice::from_ref(host), .. }));
    let certificates = holding(leaves, &json!({ "udpServices": files.collect::<Value>() }))?.certificates().await?;
    let desired = [("current", &current), ("renewed", &renewed), ("unloaded", &unloaded), ("missing", &missing)].map(|(file, certificate)| (CertificateName::Named(file), certificate));
    let changes = certificates.changes(desired, |name| name == CertificateName::Named("left"));
    let expected = [("left", None), ("missing", Some(&missing)), ("renewed", Some(&renewed)), ("unloaded", Some(&unloaded))];
    assert_eq!(changes, BTreeMap::from(expected.map(|(file, certificate)| (CertificateName::Named(file), certificate))));
    Ok(())
}
