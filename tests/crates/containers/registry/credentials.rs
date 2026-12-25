use core::assert_matches;

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_registry::credentials::HostCredential;
use zirbana_registry::{AuthConfig, Credential, Host, RegistryError};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn core::error::Error>>;

fn stated(document: &str) -> AuthConfig { AuthConfig { document: Some(document.into()), ..AuthConfig::default() } }

fn aladdin() -> Credential { Credential::Password("Aladdin".to_owned(), "open sesame".into()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn each_host_finds_the_credential_docker_login_wrote_for_it() -> Outcome<()> {
    let home = TempDir::new()?;
    let file = home.path().join("config.json");
    let config = AuthConfig { file: Some(file.clone()), ..stated(r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"quay.io":{}}}"#) };
    let found = async |host: Host| Outcome::Ok(config.find(&host).await?.map(|held| held.credential));
    assert_eq!(found(Host::DOCKER_HUB).await?, None, "no file is written yet");
    let written = json!({ "auths": {
        "ghcr.io": { "auth": "b3RoZXI6b3RoZXI=" },
        "https://index.docker.io/v1/": { "auth": "QWxhZGRpbjpvcGVuIHNlc2FtZQ==" },
        "team.azurecr.io": { "auth": "MDAwMDAwMDA6", "identitytoken": "refresh" },
    } });
    fs_err::write(&file, written.to_string())?;
    assert_eq!(found("ghcr.io".parse()?).await?, Some(aladdin()), "the stated document precedes the file");
    assert_eq!(found(Host::DOCKER_HUB).await?, Some(aladdin()), "Docker Hub is known by its legacy address");
    assert_eq!(found("team.azurecr.io".parse()?).await?, Some(Credential::Identity("refresh".into())));
    assert_eq!((found("quay.io".parse()?).await?, found("registry.example".parse()?).await?), (None, None), "an empty entry and no entry");
    Ok(())
}

#[rstest]
#[case::unreadable(r#"{"auths":{"ghcr.io":{"auth":"Aladdin:open sesame"}}}"#)]
#[case::helper_that_is_not_installed(r#"{"auths":{"quay.io":{"auth":"open sesame"}},"credHelpers":{"ghcr.io":"zirbana-fixture-absent"}}"#)]
#[tokio::test]
async fn a_credential_that_cannot_be_read_names_its_registry_and_no_secret(#[case] document: &str) -> Outcome<()> {
    let refused = stated(document).find(&"ghcr.io".parse()?).await;
    assert_matches!(&refused, Err(RegistryError::Credential { host, .. }) if host.to_string() == "ghcr.io", "{document}");
    let held = HostCredential { host: "ghcr.io".parse()?, credential: aladdin() };
    assert!(!format!("{refused:?} {held:?} {:?}", stated(document)).contains("sesame"));
    Ok(())
}

#[rstest]
#[case::name("ghcr.io", true)]
#[case::port("ghcr.io:5000", true)]
#[case::scheme("https://ghcr.io", false)]
#[case::port_that_is_no_number("ghcr.io:https", false)]
#[case::port_zero("ghcr.io:0", false)]
#[case::port_with_a_leading_zero("ghcr.io:0443", false)]
#[case::port_past_the_last("ghcr.io:65536", false)]
fn a_registry_host_is_a_lower_case_name_with_a_port_that_can_be_reached(#[case] text: &str, #[case] is_host: bool) {
    assert_eq!(text.parse::<Host>().is_ok_and(|host| host.to_string() == text), is_host, "{text}");
}
