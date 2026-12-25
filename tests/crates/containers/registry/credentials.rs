use core::assert_matches;

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{AuthConfig, Credential, Host, RegistryError};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn core::error::Error>>;

fn aladdin() -> Credential { Credential::Password("Aladdin".to_owned(), "open sesame".into()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn each_host_finds_the_credential_docker_login_wrote_for_it_in_whichever_source_can_be_read() -> Outcome<()> {
    const STATED: &str = r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"quay.io":{}}}"#;
    let home = TempDir::new()?;
    let file = home.path().join("config.json");
    let found = async |document: &str, host: &str| {
        let config = AuthConfig { document: Some(document.into()), file: Some(file.clone()), ..AuthConfig::default() };
        Outcome::Ok(config.find(&host.parse()?).await?.map(|held| held.credential))
    };
    assert_eq!(found(STATED, "docker.io").await?, None, "no file is written yet");
    let written = json!({ "auths": {
        "ghcr.io": { "auth": "b3RoZXI6b3RoZXI=" },
        "https://index.docker.io/v1/": { "auth": "QWxhZGRpbjpvcGVuIHNlc2FtZQ==" },
        "team.azurecr.io": { "auth": "MDAwMDAwMDA6", "identitytoken": "refresh" },
    } });
    fs_err::write(&file, written.to_string())?;
    assert_eq!(found(STATED, "ghcr.io").await?, Some(aladdin()), "the stated document precedes the file");
    assert_eq!(found(STATED, "team.azurecr.io").await?, Some(Credential::Identity("refresh".into())));
    assert_eq!((found(STATED, "quay.io").await?, found(STATED, "registry.example").await?), (None, None), "an empty entry and no entry");
    assert_eq!(found("no JSON", "docker.io").await?, Some(aladdin()), "Docker Hub by its legacy address, in the file beside an unreadable document");
    fs_err::write(&file, "no JSON")?;
    assert_eq!(found(STATED, "ghcr.io").await?, Some(aladdin()), "the document beside an unreadable file");
    Ok(())
}

#[rstest]
#[case::unreadable(r#"{"auths":{"ghcr.io":{"auth":"Aladdin:open sesame"}}}"#)]
#[case::helper_that_is_not_installed(r#"{"auths":{"quay.io":{"auth":"open sesame"}},"credHelpers":{"ghcr.io":"zirbana-fixture-absent"}}"#)]
#[tokio::test]
async fn a_credential_that_cannot_be_read_names_its_registry_and_no_secret(#[case] document: &str) -> Outcome<()> {
    let config = AuthConfig { document: Some(document.into()), ..AuthConfig::default() };
    let refused = config.find(&"ghcr.io".parse()?).await;
    assert_matches!(&refused, Err(RegistryError::Credential { host, .. }) if host.to_string() == "ghcr.io", "{document}");
    let held = HostCredential { host: Host::DOCKER_HUB, credential: aladdin() };
    assert!(!format!("{refused:?} {held:?} {config:?}").contains("sesame"));
    Ok(())
}

#[rstest]
#[case::port("ghcr.io:5000", Some("ghcr.io:5000"))]
#[case::upper_case("GHCR.io", Some("ghcr.io"))]
#[case::scheme("https://ghcr.io", None)]
#[case::port_with_a_leading_zero("ghcr.io:0443", None)]
#[case::port_past_the_last("ghcr.io:65536", None)]
fn a_registry_host_is_a_name_with_a_port_that_can_be_reached(#[case] text: &str, #[case] host: Option<&str>) {
    assert_eq!(text.parse::<Host>().ok().map(|read| read.to_string()).as_deref(), host, "{text}");
}
