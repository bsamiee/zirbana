use core::{error::Error, time::Duration};
use std::collections::BTreeMap;

use async_trait::async_trait;
use base64::{Engine, prelude::BASE64_STANDARD};
use http::StatusCode;
use rcgen::{CertificateParams, KeyPair, date_time_ymd};
use rstest::rstest;
use secrecy::SecretSlice;
use serde_json::{Value, json};
use zirbana_reverse_proxy::traefik::{Certificate, CertificateName, HealthRequest, Host, Proxy, RouteError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Listing {
    certificates: Value,
    configuration: Value,
    account: Value,
}

#[async_trait]
impl Host for Listing {
    async fn read(&self, _: &str) -> Result<Option<Vec<u8>>, RouteError> { Ok(Some(self.account.to_string().into_bytes())) }
    async fn write(&self, _: &BTreeMap<String, Option<SecretSlice<u8>>>) -> Result<(), RouteError> { Ok(()) }
    async fn restart_with(&self, _: &BTreeMap<String, SecretSlice<u8>>) -> Result<(), RouteError> { Ok(()) }
    async fn get(&self, _: &[String]) -> Result<Vec<u8>, RouteError> { Ok([&self.configuration, &json!([]), &self.certificates].map(Value::to_string).concat().into_bytes()) }
    async fn check(&self, _: &[HealthRequest]) -> Result<Vec<Result<StatusCode, String>>, RouteError> { Ok(Vec::new()) }
    async fn log(&self) -> Result<Vec<u8>, RouteError> { Ok(Vec::new()) }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn proxy(certificates: Value, configuration: Value, account: Value) -> Proxy<Listing> { Proxy { host: Listing { certificates, configuration, account }, directory: "/routes".to_owned(), .. } }

fn leaf(fingerprint: &str, common_name: &str, sans: &[&str]) -> Value {
    json!({ "name": fingerprint, "commonName": common_name, "sans": sans, "notBefore": "2026-01-01T00:00:00Z", "notAfter": "2027-01-01T00:00:00Z" })
}

fn issued(host: &str, year: i32) -> Result<[String; 2], rcgen::Error> {
    let (key, mut contents) = (KeyPair::generate()?, CertificateParams::new([host.to_owned()])?);
    contents.not_after = date_time_ymd(year, 1, 1);
    Ok([contents.self_signed(&key)?.pem(), key.serialize_pem()])
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::exact_name_over_a_wildcard("api.example.com", &["api.example.com"], &["*.example.com"], true)]
#[case::wildcard_above_an_exact_name("api.two.test", &["*.two.test"], &["*.a.test", "api.two.test"], true)]
#[case::common_name_differing_in_case("api.nine.test", &["API.nine.test"], &["api.nine.test"], true, "api.nine.test")]
#[case::common_name_absent_from_sans("legacy.one.test", &["other.one.test"], &["*.one.test"], false, "legacy.one.test")]
#[case::wildcard_over_a_top_level_domain("example.com", &["*.com"], &["*.b.test", "example.com"], false)]
#[case::name_in_capitals("api.example.com", &["API.Example.COM"], &[], true)]
#[case::wildcard_in_capitals("api.example.com", &["*.Example.COM"], &[], true)]
#[case::wildcard_for_itself("*.example.com", &["*.example.com"], &["example.com"], true)]
#[case::wildcard_for_the_name_below_it("example.com", &["*.example.com"], &[], false)]
#[case::wildcard_for_a_name_one_label_deeper("v1.api.example.com", &["*.example.com"], &[], false)]
#[case::wildcard_within_a_label("api.example.com", &["a*.example.com"], &[], false)]
#[case::names_that_a_custom_fallback_has_too("api.example.com", &["WWW.example.com", "api.example.com"], &["api.example.com", "www.example.com"], false)]
#[tokio::test]
async fn the_leaf_traefik_serves_decides_even_beside_one_a_client_would_accept(
    #[case] host: &str,
    #[case] served: &[&str],
    #[case] unused: &[&str],
    #[case] is_accepted: bool,
    #[case(default(""))] common_name: &str,
) -> Result<(), Box<dyn Error>> {
    let [served, unused] = [leaf("served", common_name, served), leaf("unused", "", unused)];
    for leaves in [json!([served, unused]), json!([unused, served])] {
        let loaded = proxy(leaves.clone(), json!({}), json!({})).loaded().await?;
        assert_eq!(loaded.certificate(&host.parse()?).map(|certificate| &*certificate.fingerprint), is_accepted.then_some("served"), "{host} from {leaves}");
    }
    Ok(())
}

#[rstest]
#[case::still_valid(2100, true)]
#[case::ended(2020, false)]
#[tokio::test]
async fn a_certificate_of_the_resolver_serves_its_name_until_it_has_ended(#[case] year: i32, #[case] is_taken: bool) -> Result<(), Box<dyn Error>> {
    let [certificate, key] = issued("api.example.com", year)?.map(|text| BASE64_STANDARD.encode(text));
    let account = json!({ "acme": { "Certificates": [{ "certificate": certificate, "key": key }] } });
    let resolving = json!({ "services": { "acme-http@internal": {} } });
    let certified = proxy(json!([]), resolving, account).certify(&"api.example.com".parse()?, Duration::ZERO).await;
    assert_eq!(certified.is_ok(), is_taken, "{certified:?}");
    Ok(())
}

#[tokio::test]
async fn files_that_are_missing_former_unloaded_or_left_are_what_has_to_change() -> Result<(), Box<dyn Error>> {
    let [current, renewed, unloaded, missing] = ["a.test", "b.test", "c.test", "d.test"].try_map(|host| Ok::<_, Box<dyn Error>>(issued(host, 2100)?.concat().parse::<Certificate>()?))?;
    let [served, held] = [&current, &unloaded].map(Certificate::fingerprint);
    let files = [("current", served.as_str()), ("renewed", "former"), ("unloaded", held.as_str()), ("left", "left"), ("foreign", "foreign")].map(|(file, fingerprint)| {
        let marker = json!({ "certificate": { "name": file, "fingerprint": fingerprint } });
        (format!("{file}.certificate@file"), json!({ "loadBalancer": { "servers": [{ "address": marker.to_string() }, { "address": "0".repeat(64) }] } }))
    });
    let leaves = json!([leaf(&served, "", &["a.test"]), leaf("former", "", &["b.test"]), leaf("left", "", &["e.test"]), leaf("foreign", "", &["f.test"])]);
    let loaded = proxy(leaves, json!({ "udpServices": files.into_iter().collect::<Value>() }), json!({})).loaded().await?;
    let desired = [("current", &current), ("renewed", &renewed), ("unloaded", &unloaded), ("missing", &missing)].map(|(file, certificate)| (CertificateName::Named(file), certificate));
    let changes = loaded.certificate_changes(desired, |name| name == CertificateName::Named("left"), |_| false).files;
    let expected = [("left", None), ("missing", Some(&missing)), ("renewed", Some(&renewed)), ("unloaded", Some(&unloaded))];
    assert_eq!(changes, BTreeMap::from(expected.map(|(file, certificate)| (CertificateName::Named(file), certificate))));
    Ok(())
}
