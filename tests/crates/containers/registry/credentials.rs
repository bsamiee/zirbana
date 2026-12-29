use core::assert_matches;

use docker_credential::CredentialRetrievalError;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_registry::{AuthConfig, Credential, Host};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn core::error::Error>>;

fn aladdin() -> Credential { Credential::Password("Aladdin".to_owned(), "open sesame".into()) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn docker_credentials_follow_configuration_precedence() -> Outcome<()> {
    const STATED: &str = r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"quay.io":{}}}"#;
    let home = TempDir::new()?;
    let file = home.path().join("config.json");
    let found = async |document: &str, host: &str| {
        let config = AuthConfig { document: Some(document.into()), file: Some(file.clone()), ..AuthConfig::default() };
        Outcome::Ok(config.find(&host.parse()?).await?)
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
    assert_eq!(found(STATED, "docker.io").await?, Some(aladdin()), "Docker Hub by its legacy address");
    let malformed = AuthConfig { document: Some("no JSON".into()), file: Some(file.clone()), ..AuthConfig::default() };
    assert_matches!(malformed.find(&Host::DOCKER_HUB).await, Err(unread) if unread.host == Host::DOCKER_HUB);
    fs_err::write(&file, "no JSON")?;
    assert_eq!(found(STATED, "ghcr.io").await?, Some(aladdin()), "the document beside an unreadable file");
    Ok(())
}

#[rstest]
#[case::canonical("docker.io")]
#[case::registry("registry-1.docker.io")]
#[case::index("index.docker.io")]
#[tokio::test]
async fn docker_hub_login_in_the_supplied_document_precedes_a_saved_login(#[case] name: &str) -> Outcome<()> {
    let home = TempDir::new()?;
    let file = home.path().join("config.json");
    fs_err::write(&file, r#"{"auths":{"https://index.docker.io/v1/":{"auth":"b3RoZXI6b3RoZXI="}}}"#)?;
    let document = json!({
        "auths": { "https://index.docker.io/v1/": { "email": "user@example.org", "auth": "" }, name: { "auth": "QWxhZGRpbjpvcGVuIHNlc2FtZQ==" } },
        "credsStore": "fixture-absent"
    });
    let config = AuthConfig { document: Some(document.to_string().into()), file: Some(file), ..AuthConfig::default() };
    assert_eq!(config.find(&Host::DOCKER_HUB).await?, Some(aladdin()), "{name}");
    Ok(())
}

#[tokio::test]
async fn docker_hub_compares_login_fields_only_at_the_selected_address() -> Outcome<()> {
    let supplied = json!({ "auths": {
        "docker.io": { "identitytoken": "", "auth": "QWxhZGRpbjpvcGVuIHNlc2FtZQ==" },
        "index.docker.io": { "username": "other", "password": "other" }
    } });
    let config = AuthConfig { document: Some(supplied.to_string().into()), ..AuthConfig::default() };
    assert_eq!(config.find(&Host::DOCKER_HUB).await?, Some(aladdin()));
    Ok(())
}

#[rstest]
#[case::unreadable("ghcr.io", r#"{"auths":{"ghcr.io":{"auth":"Aladdin:open sesame"}}}"#, CredentialRetrievalError::CredentialDecodingError)]
#[case::malformed_hub_login("docker.io", r#"{"auths":{"docker.io":{"auth":"!"},"index.docker.io":{"auth":"b3RoZXI6b3RoZXI="}}}"#, CredentialRetrievalError::CredentialDecodingError)]
#[case::helper_precedes_other_hub_logins(
    "registry-1.docker.io",
    r#"{"auths":{"https://index.docker.io/v1/":{"auth":"b3RoZXI6b3RoZXI="}},"credHelpers":{"docker.io":"fixture-absent"}}"#,
    CredentialRetrievalError::HelperCommunicationError
)]
#[tokio::test]
async fn credential_errors_identify_the_registry(#[case] registry: &str, #[case] document: &str, #[case] expected: CredentialRetrievalError) -> Outcome<()> {
    let config = AuthConfig { document: Some(document.into()), ..AuthConfig::default() };
    let host = registry.parse()?;
    let failure = config.find(&host).await.err().ok_or("expected an unreadable login")?;
    let cause = failure.source.get_ref().and_then(|error| error.downcast_ref::<CredentialRetrievalError>());
    assert_eq!((&failure.host, cause), (&host, Some(&expected)), "{registry}");
    Ok(())
}

#[rstest]
#[case::port("ghcr.io:5000", Some("ghcr.io:5000"))]
#[case::upper_case("GHCR.io", Some("ghcr.io"))]
#[case::scheme("https://ghcr.io", None)]
#[case::port_with_a_leading_zero("ghcr.io:0443", None)]
#[case::port_past_the_last("ghcr.io:65536", None)]
fn registry_hosts_parse_with_optional_ports(#[case] text: &str, #[case] host: Option<&str>) {
    assert_eq!(text.parse::<Host>().ok().map(|read| read.to_string()).as_deref(), host, "{text}");
}
