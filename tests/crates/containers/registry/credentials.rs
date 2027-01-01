use core::{assert_matches, error::Error};

use rstest::rstest;
use tempfile::TempDir;
use zirbana_registry::credentials::CredentialError;
use zirbana_registry::{AuthConfig, Credential, Credentials, Host};

// --- [VALUES] --------------------------------------------------------------------------

const ALADDIN: Option<(&str, &str)> = Some(("Aladdin", "open sesame"));

const WRITTEN: &str = r#"{
    "auths": {
        "ghcr.io": { "auth": "b3RoZXI6b3RoZXI=" },
        "https://index.docker.io/v1/": { "auth": "QWxhZGRpbjpvcGVuIHNlc2FtZQ==" },
        "https://index.docker.io/v1/refresh-token": { "auth": "b3RoZXI6b3RoZXI=" },
        "team.azurecr.io": { "auth": "MDAwMDAwMDA6", "identitytoken": "refresh" }
    },
    "credHelpers": { "docker.io": "fixture-absent" }
}"#;

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::stated_before_the_file("ghcr.io", Some(WRITTEN), ALADDIN)]
#[case::stated_beside_an_unreadable_file("ghcr.io", Some("no JSON"), ALADDIN)]
#[case::in_the_file_where_none_is_stated("team.azurecr.io", Some(WRITTEN), Some(("00000000-0000-0000-0000-000000000000", "refresh")))]
#[case::of_docker_hub_at_the_address_docker_writes("docker.io", Some(WRITTEN), ALADDIN)]
#[case::under_an_empty_entry("quay.io", Some(WRITTEN), None)]
#[case::without_an_entry("registry.example", Some(WRITTEN), None)]
#[case::without_a_file("docker.io", None, None)]
#[tokio::test]
async fn a_login_is_found_where_docker_keeps_it(#[case] host: &str, #[case] written: Option<&str>, #[case] expected: Option<(&str, &str)>) -> Outcome<()> {
    const STATED: &str = r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"quay.io":{}}}"#;
    let home = TempDir::new()?;
    let file = home.path().join("config.json");
    written.into_iter().try_for_each(|text| fs_err::write(&file, text))?;
    let login = AuthConfig { document: Some(STATED.into()), file: Some(file), ..AuthConfig::default() }.find(&host.parse()?).await?;
    assert_eq!(login.as_ref().map(Credential::basic), expected);
    Ok(())
}

#[tokio::test]
async fn an_entry_for_a_host_precedes_every_document() -> Outcome<()> {
    let hosts = [(Host::GITHUB, Credential::Identity("own".into()))].into();
    let login = AuthConfig { hosts, document: Some("no JSON".into()), ..AuthConfig::default() }.find(&Host::GITHUB).await?;
    assert_eq!(login.as_ref().map(|login| login.basic().1), Some("own"));
    Ok(())
}

#[rstest]
#[case::document_that_is_no_json("ghcr.io", "no JSON")]
#[case::login_that_is_not_encoded("ghcr.io", r#"{"auths":{"ghcr.io":{"auth":"Aladdin:open sesame"}}}"#)]
#[case::helper_that_is_absent("registry-1.docker.io", r#"{"credHelpers":{"docker.io":"fixture-absent"}}"#)]
#[tokio::test]
async fn a_login_that_cannot_be_read_ends_the_lookup_with_its_registry(#[case] registry: Host, #[case] document: &str) {
    let login = AuthConfig { document: Some(document.into()), ..AuthConfig::default() }.find(&registry).await;
    assert_matches!(login, Err(CredentialError::DockerConfig { host, .. }) if host == registry);
}

#[rstest]
#[case::port("ghcr.io:5000", Some("ghcr.io:5000"))]
#[case::upper_case("GHCR.io", Some("ghcr.io"))]
#[case::docker_hub_by_its_index("index.docker.io", Some("docker.io"))]
#[case::docker_hub_by_its_registry("registry-1.docker.io", Some("docker.io"))]
#[case::ipv4("127.0.0.1:5000", Some("127.0.0.1:5000"))]
#[case::ipv6("[::1]:5000", Some("[::1]:5000"))]
#[case::ipv6_spelled_out("[0:0:0:0:0:0:0:1]", Some("[::1]"))]
#[case::ipv6_without_brackets("::1", Some("[::1]"))]
#[case::scheme("https://ghcr.io", None)]
#[case::name_of_a_repository("ghcr", None)]
#[case::port_with_a_leading_zero("ghcr.io:0443", None)]
#[case::port_past_the_last("ghcr.io:65536", None)]
fn a_registry_has_one_name_for_each_spelling_of_its_host(#[case] text: &str, #[case] host: Option<&str>) {
    assert_eq!(text.parse::<Host>().ok().map(|read| read.to_string()).as_deref(), host, "{text}");
}
