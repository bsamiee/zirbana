use core::assert_matches;

use docker_credential::CredentialRetrievalError;
use rstest::rstest;
use tempfile::TempDir;
use zirbana_registry::credentials::InvalidHost;
use zirbana_registry::{AuthConfig, Credential, Host, RegistryError};

// --- [FIXTURES] ------------------------------------------------------------------------

const DOCUMENT: &str = r#"{"auths":{"https://index.docker.io/v1/":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"ghcr.io":{"auth":"U2luYmFkOnNldmVuOnZveWFnZXM="},"quay.io":{}},"psFormat":"table"}"#;

fn stated(document: &str) -> AuthConfig { AuthConfig { document: Some(document.into()), ..AuthConfig::default() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::docker_hub(Host::DOCKER_HUB, Some(Credential::Password("Aladdin".to_owned(), "open sesame".into())))]
#[case::token_with_a_colon("ghcr.io".parse()?, Some(Credential::Password("Sinbad".to_owned(), "seven:voyages".into())))]
#[case::entry_docker_login_leaves_empty("quay.io".parse()?, None)]
#[case::host_with_no_entry("registry.example".parse()?, None)]
#[tokio::test]
async fn docker_s_own_form_gives_each_host_its_user_and_token(#[case] host: Host, #[case] expected: Option<Credential>) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(stated(DOCUMENT).find(&host).await?.map(|held| held.credential), expected, "{host}");
    Ok(())
}

#[tokio::test]
async fn an_identity_token_stays_distinct_from_a_password() -> Result<(), Box<dyn core::error::Error>> {
    let held = stated(r#"{"auths":{"team.azurecr.io":{"auth":"MDAwMDAwMDA6","identitytoken":"refresh"}}}"#).find(&"team.azurecr.io".parse()?).await?;
    assert_eq!(held.map(|held| held.credential), Some(Credential::Identity("refresh".into())));
    Ok(())
}

#[tokio::test]
async fn the_stated_document_precedes_the_file_docker_login_writes() -> Result<(), Box<dyn core::error::Error>> {
    let home = TempDir::new()?;
    let file = home.path().join("config.json");
    let (hub, ghcr) = (Host::DOCKER_HUB, "ghcr.io".parse::<Host>()?);
    let config = AuthConfig { file: Some(file.clone()), ..stated(r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}"#) };
    assert_eq!(config.find(&hub).await?, None, "an absent file holds no credential");
    fs_err::write(&file, DOCUMENT)?;
    let expected = Some(Credential::Password("Aladdin".to_owned(), "open sesame".into()));
    let found = async |host| Ok::<_, RegistryError>(config.find(host).await?.map(|held| held.credential));
    assert_eq!((found(&ghcr).await?, found(&hub).await?), (expected.clone(), expected), "the document answers for its own host and the file for the rest");
    Ok(())
}

#[rstest]
#[case::no_colon(r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbg=="}}}"#, CredentialRetrievalError::CredentialDecodingError)]
#[case::no_base64(r#"{"auths":{"ghcr.io":{"auth":"Aladdin:open sesame"}}}"#, CredentialRetrievalError::CredentialDecodingError)]
#[case::no_utf8(r#"{"auths":{"ghcr.io":{"auth":"//46/Q=="}}}"#, CredentialRetrievalError::CredentialDecodingError)]
#[case::helper_that_is_not_installed(r#"{"credHelpers":{"ghcr.io":"zirbana-fixture-absent"}}"#, CredentialRetrievalError::HelperCommunicationError)]
#[case::text_that_is_no_document(r#"{"auths":{"ghcr.io":"Aladdin:open sesame"}}"#, CredentialRetrievalError::ConfigReadError)]
#[tokio::test]
async fn a_credential_that_cannot_be_read_names_its_registry_and_not_the_text(#[case] document: &str, #[case] reason: CredentialRetrievalError) -> Result<(), Box<dyn core::error::Error>> {
    let refused = stated(document).find(&"ghcr.io".parse()?).await;
    assert_matches!(&refused, Err(RegistryError::Credential { host, source, .. }) if host.to_string() == "ghcr.io" && *source == reason, "{document}");
    assert!(!format!("{refused:?}").contains("sesame"), "the failure keeps the secret out");
    Ok(())
}

#[rstest]
#[case::host_with_a_scheme("https://ghcr.io")]
#[case::port_that_is_no_number("ghcr.io:https")]
fn text_that_is_no_registry_host_is_refused_as_written(#[case] text: &str) {
    assert_eq!(text.parse::<Host>(), Err(InvalidHost(text.to_owned())));
}
