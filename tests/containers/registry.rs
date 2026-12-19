use core::assert_matches;

use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::error::Category;
use zirbana_document::{Refusal, Registry, Rule};
use zirbana_image::{AuthConfig, AuthConfigError, Unpaired};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Auth(#[from] AuthConfigError),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECODE]

#[test]
fn docker_s_own_form_gives_each_host_its_user_and_token() -> Result<(), Failure> {
    let text = r#"{"auths":{"https://index.docker.io/v1/":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuOnNlc2FtZQ=="}}}"#;
    let (held, hub, ghcr) = (text.parse::<AuthConfig>()?, Registry::try_new("docker.io")?, Registry::try_new("ghcr.io")?);
    let read = held.auths.iter().map(|(host, credential)| (host, credential.user(), credential.token().expose_secret())).collect::<Vec<_>>();
    assert_eq!(read, [(&hub, "Aladdin", "open sesame"), (&ghcr, "Aladdin", "open:sesame")], "Docker Hub under its v1 URL, and a token holding a `:` split at the first: {text}");
    Ok(())
}

#[rstest]
#[case::creds_store_beside_auths(r#"{"auths":{},"credsStore":"desktop"}"#, "credsStore")]
#[case::two_keys_of_one_host(r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuOnNlc2FtZQ=="}}}"#, "auths")]
fn a_form_docker_holds_beside_auths_is_refused_at_its_path(#[case] text: &str, #[case] path: &str) {
    assert_matches!(text.parse::<AuthConfig>(), Err(AuthConfigError::Unread { path: at, category: Category::Data }) if at.to_string() == path, "{text}");
}

#[rstest]
#[case::docker_hub_by_its_registry("docker.io")]
#[case::host_with_a_scheme("https://ghcr.io")]
fn an_entry_keyed_by_no_registry_host_is_refused_as_written(#[case] key: &str) {
    let text = format!(r#"{{"auths":{{"{key}":{{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}}}}"#);
    let want = vec![(key.to_owned(), Unpaired::Host(Refusal::Value { rule: Rule::Registry, found: key.to_owned() }))];
    assert_matches!(text.parse::<AuthConfig>(), Err(AuthConfigError::Refused(refused)) if Vec::from(refused.clone()) == want, "{text}");
}

#[rstest]
#[case::no_colon("QWxhZGRpbg==", Unpaired::Pair)]
#[case::no_base64("Aladdin:open sesame", Unpaired::Base64)]
#[case::no_utf8("//46/Q==", Unpaired::Utf8)]
fn an_auth_that_is_no_user_and_token_is_refused_by_its_key(#[case] auth: &str, #[case] reason: Unpaired) {
    let text = format!(r#"{{"auths":{{"ghcr.io":{{"auth":"{auth}"}}}}}}"#);
    assert_matches!(text.parse::<AuthConfig>(), Err(AuthConfigError::Refused(refused)) if Vec::from(refused.clone()) == vec![("ghcr.io".to_owned(), reason)], "{text}");
}

#[test]
fn every_refused_entry_is_named_where_another_is_held() {
    let text = r#"{"auths":{"docker.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"ghcr.io":{"auth":"QWxhZGRpbg=="},"quay.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}"#;
    let want = vec![("docker.io".to_owned(), Unpaired::Host(Refusal::Value { rule: Rule::Registry, found: "docker.io".to_owned() })), ("ghcr.io".to_owned(), Unpaired::Pair)];
    assert_matches!(text.parse::<AuthConfig>(), Err(AuthConfigError::Refused(refused)) if Vec::from(refused.clone()) == want, "{text}");
}

#[rstest]
#[case::entry_as_its_text(r#"{"auths":{"ghcr.io":"Aladdin:open sesame"}}"#)]
fn a_refused_value_is_never_quoted(#[case] text: &str) {
    let printed = text.parse::<AuthConfig>().map_or_else(|error| error.to_string(), |held| format!("{held:?}"));
    assert!(printed.contains("`auths.ghcr.io`"), "the path, in {printed}");
    assert!(!printed.contains("Aladdin") && !printed.contains("open sesame"), "no part of the value, in {printed}");
}
