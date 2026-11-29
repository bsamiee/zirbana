use core::assert_matches;

use http::{Response, StatusCode};
use oci_spec::distribution::{ParseError, Reference};
use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::error::Category;
use url::Url;
use zirbana_planner::docker::registry::{Ask, Authorization, Next, Unread, answered};
use zirbana_planner::docker::{Pull, Signer};
use zirbana_types::{AuthConfig, AuthConfigError, Credential, Refusal, Registry, Rule, Unpaired};

// --- [CONSTANTS] -----------------------------------------------------------------------

const TAGGED: &str = "ghcr.io/bsamiee/app:1";

const DIGEST: &str = "sha256:2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae";

const TOKEN: &str = "https://ghcr.io/token?service=ghcr.io&scope=repository%3Absamiee%2Fapp%3Apull";

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Auth(#[from] AuthConfigError),
    #[error(transparent)]
    Reference(#[from] ParseError),
    #[error(transparent)]
    Answer(#[from] http::Error),
    #[error(transparent)]
    Url(#[from] url::ParseError),
    #[error(transparent)]
    Digest(#[from] oci_spec::OciSpecError),
    #[error("the auth config holds no credential")]
    Unheld,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HOSTS]

#[rstest]
#[case::docker_hub_by_its_short_name("busybox:1.37.0", "docker.io")]
#[case::docker_hub_by_its_index("index.docker.io/library/busybox:1.37.0", "docker.io")]
#[case::a_domain("ghcr.io/bsamiee/zirbana-trial-private:1", "ghcr.io")]
#[case::localhost_with_a_port("localhost:5000/zirbana/app:1", "localhost:5000")]
#[case::an_address_with_a_port("10.0.0.7:5000/app:1", "10.0.0.7:5000")]
fn a_reference_s_registry_is_the_host_it_names(#[case] text: &str, #[case] want: &str) -> Result<(), Failure> {
    assert_eq!(Registry::from(&text.parse::<Reference>()?), Registry::try_new(want)?, "registry of {text}");
    Ok(())
}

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
#[case::identity_token_in_an_entry(r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ==","identitytoken":"x"}}}"#, "auths.ghcr.io.identitytoken")]
#[case::password_in_place_of_auth(r#"{"auths":{"ghcr.io":{"username":"Aladdin","password":"x"}}}"#, "auths.ghcr.io.username")]
#[case::two_keys_of_one_host(r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="},"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuOnNlc2FtZQ=="}}}"#, "auths")]
fn a_form_docker_holds_beside_auths_is_refused_at_its_path(#[case] text: &str, #[case] path: &str) {
    assert_matches!(text.parse::<AuthConfig>(), Err(AuthConfigError::Unread { path: at, category: Category::Data }) if at.to_string() == path, "{text}");
}

#[rstest]
#[case::docker_hub_by_its_registry("docker.io")]
#[case::docker_hub_by_its_index("index.docker.io")]
#[case::host_with_a_scheme("https://ghcr.io")]
#[case::host_with_a_path("ghcr.io/bsamiee")]
#[case::word_with_no_dot("ghcr")]
fn an_entry_keyed_by_no_registry_host_is_refused_as_written(#[case] key: &str) {
    let text = format!(r#"{{"auths":{{"{key}":{{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}}}}"#);
    let want = vec![(key.to_owned(), Unpaired::Host(Refusal::Value { rule: Rule::Registry, found: key.to_owned() }))];
    assert_matches!(text.parse::<AuthConfig>(), Err(AuthConfigError::Refused(refused)) if Vec::from(refused.clone()) == want, "{text}");
}

#[rstest]
#[case::no_colon("QWxhZGRpbg==", Unpaired::Pair)]
#[case::no_token("QWxhZGRpbjo=", Unpaired::Pair)]
#[case::no_user("Om9wZW4gc2VzYW1l", Unpaired::Pair)]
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
#[case::auth_as_its_text(r#"{"auths":{"ghcr.io":{"auth":"Aladdin:open sesame"}}}"#)]
fn a_refused_value_is_never_quoted(#[case] text: &str) {
    let printed = text.parse::<AuthConfig>().map_or_else(|error| error.to_string(), |held| format!("{held:?}"));
    assert!(printed.contains("`auths.ghcr.io`"), "the path, in {printed}");
    assert!(!printed.contains("Aladdin") && !printed.contains("open sesame"), "no part of the value, in {printed}");
}

// --- [ANSWERS]

fn held() -> Result<AuthConfig, Failure> { Ok(r#"{"auths":{"ghcr.io":{"auth":"QWxhZGRpbjpvcGVuIHNlc2FtZQ=="}}}"#.parse::<AuthConfig>()?) }

fn aladdin() -> Result<Credential, Failure> { held()?.auths.into_values().next().ok_or(Failure::Unheld) }

fn answer(status: StatusCode, headers: &[(&str, &str)], body: &'static str) -> Result<Response<&'static str>, Failure> {
    Ok(headers.iter().fold(Response::builder().status(status), |built, (name, value)| built.header(*name, *value)).body(body)?)
}

fn anonymous_head(_: Url) -> Ask<'static> { Ask::Manifest { authorization: None } }

fn anonymous_token(url: Url) -> Ask<'static> { Ask::Token { url, credential: None } }

fn anonymous_bearer(url: Url) -> Ask<'static> { Ask::Manifest { authorization: Some(Authorization::Bearer { token: SecretString::from("abc"), url, credential: None }) } }

#[rstest]
#[case::a_tag_at_the_digest_its_registry_states(anonymous_head, TAGGED, DIGEST)]
#[case::a_digest_at_its_own(
    anonymous_head,
    "ghcr.io/bsamiee/app@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
    "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
)]
#[case::a_tag_under_an_anonymous_token(anonymous_bearer, TAGGED, DIGEST)]
fn a_manifest_answered_anonymously_is_read_at_one_digest(#[case] asked: fn(Url) -> Ask<'static>, #[case] text: &str, #[case] want: &str) -> Result<(), Failure> {
    let (config, stated) = (held()?, answer(StatusCode::OK, &[("docker-content-digest", DIGEST)], "")?);
    let read = answered(&text.parse::<Reference>()?, &config, &asked(Url::parse(TOKEN)?), &stated);
    assert_matches!(read, Ok(Next::Pull(Pull::Anonymous { digest })) if digest.as_ref() == want, "{text}: a tag at the digest its registry states, a digest at its own, and no credential though one is held");
    Ok(())
}

#[rstest]
#[case::no_digest_stated(None)]
#[case::a_digest_that_is_no_text(Some(b"sha256:\xff".as_slice()))]
fn a_manifest_answered_with_no_readable_digest_names_its_header(#[case] stated: Option<&[u8]>) -> Result<(), Failure> {
    let config = AuthConfig::default();
    let answer = stated.into_iter().fold(Response::builder().status(StatusCode::OK), |built, bytes| built.header("docker-content-digest", bytes)).body("")?;
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &Ask::Manifest { authorization: None }, &answer);
    assert_matches!(read, Err(Unread::Digestless { header }) if header == "docker-content-digest", "{stated:?}");
    Ok(())
}

#[rstest]
#[case::ghcr_s_token(&[("www-authenticate", r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:bsamiee/app:pull""#)], TOKEN)]
#[case::docker_hub_s_token_past_its_error(
    &[("www-authenticate", r#"Bearer realm="https://auth.docker.io/token",service="registry.docker.io",scope="repository:bsamiee/app:pull",error="insufficient_scope""#)],
    "https://auth.docker.io/token?service=registry.docker.io&scope=repository%3Absamiee%2Fapp%3Apull"
)]
#[case::bearer_over_an_earlier_basic(
    &[("www-authenticate", r#"Basic realm="registry""#), ("www-authenticate", r#"Bearer realm="https://ghcr.io/token",service="ghcr.io""#)],
    "https://ghcr.io/token?service=ghcr.io"
)]
#[case::a_realm_holding_a_query(
    &[("www-authenticate", r#"Bearer realm="https://auth.example/token?account=ci",service="registry.example",scope="repository:bsamiee/app:pull""#)],
    "https://auth.example/token?account=ci&service=registry.example&scope=repository%3Absamiee%2Fapp%3Apull"
)]
fn a_bearer_challenge_asks_its_realm_for_an_anonymous_token_of_its_service_and_scope(#[case] headers: &[(&str, &str)], #[case] want: &str) -> Result<(), Failure> {
    let (config, challenged) = (held()?, answer(StatusCode::UNAUTHORIZED, headers, "")?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &Ask::Manifest { authorization: None }, &challenged);
    assert_matches!(read, Ok(Next::Ask(Ask::Token { url, credential: None })) if url.as_str() == want, "{headers:?}, with a credential of `ghcr.io` held");
    Ok(())
}

#[rstest]
#[case::basic_alone(StatusCode::UNAUTHORIZED, &[("www-authenticate", r#"Basic realm="ghcr.io""#)])]
#[case::forbidden_with_no_challenge(StatusCode::FORBIDDEN, &[])]
fn a_manifest_refused_under_no_bearer_challenge_is_asked_again_under_the_held_credential(#[case] status: StatusCode, #[case] headers: &[(&str, &str)]) -> Result<(), Failure> {
    let (config, refused) = (held()?, answer(status, headers, "")?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &Ask::Manifest { authorization: None }, &refused);
    assert_matches!(read, Ok(Next::Ask(Ask::Manifest { authorization: Some(Authorization::Basic { credential }) })) if *credential == aladdin()?, "{status} under {headers:?}");
    Ok(())
}

#[rstest]
#[case::no_challenge(&[], 0)]
#[case::a_challenge_that_does_not_parse(&[("www-authenticate", r#"Bearer realm="https://ghcr.io/token"#)], 1)]
#[case::a_scheme_no_registry_signs_by(&[("www-authenticate", r#"Digest realm="registry",nonce="7a1f""#)], 0)]
#[case::a_realm_that_is_no_url(&[("www-authenticate", r#"Bearer realm="/token",service="ghcr.io""#)], 1)]
fn a_refusal_with_no_readable_challenge_carries_each_parse_failure(#[case] headers: &[(&str, &str)], #[case] failures: usize) -> Result<(), Failure> {
    let (config, refused) = (held()?, answer(StatusCode::UNAUTHORIZED, headers, "")?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &Ask::Manifest { authorization: None }, &refused);
    assert_matches!(read, Err(Unread::Unchallenged { broken }) if broken.len() == failures, "{headers:?}, with a credential of `ghcr.io` held");
    Ok(())
}

#[rstest]
#[case::token(r#"{"token":"abc"}"#)]
#[case::access_token(r#"{"access_token":"abc"}"#)]
#[case::both_as_docker_hub_answers(r#"{"token":"abc","access_token":"abc","expires_in":300,"issued_at":"2026-11-27T00:00:00Z"}"#)]
fn a_granted_token_asks_for_the_manifest_again_bearing_it(#[case] body: &'static str) -> Result<(), Failure> {
    let (config, granted) = (held()?, answer(StatusCode::OK, &[], body)?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &anonymous_token(Url::parse(TOKEN)?), &granted);
    assert_matches!(
        read,
        Ok(Next::Ask(Ask::Manifest { authorization: Some(Authorization::Bearer { token, url, credential: None }) })) if token.expose_secret() == "abc" && url.as_str() == TOKEN,
        "{body}"
    );
    Ok(())
}

#[rstest]
#[case::no_token_named(r#"{"expires_in":300}"#)]
#[case::no_json("<html>denied</html>")]
fn a_token_answer_holding_no_token_is_refused_as_undecoded(#[case] body: &'static str) -> Result<(), Failure> {
    let (config, granted) = (held()?, answer(StatusCode::OK, &[], body)?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &anonymous_token(Url::parse(TOKEN)?), &granted);
    assert_matches!(read, Err(Unread::Undecoded { source: _ }), "{body}");
    Ok(())
}

#[rstest]
#[case::token_request_unauthorized(anonymous_token, StatusCode::UNAUTHORIZED)]
#[case::token_request_forbidden(anonymous_token, StatusCode::FORBIDDEN)]
#[case::manifest_under_the_token_unauthorized(anonymous_bearer, StatusCode::UNAUTHORIZED)]
#[case::manifest_under_the_token_forbidden(anonymous_bearer, StatusCode::FORBIDDEN)]
fn an_anonymous_token_refused_asks_for_one_under_the_held_credential(#[case] asked: fn(Url) -> Ask<'static>, #[case] status: StatusCode) -> Result<(), Failure> {
    let (config, refused) = (held()?, answer(status, &[], "")?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &asked(Url::parse(TOKEN)?), &refused);
    assert_matches!(read, Ok(Next::Ask(Ask::Token { url, credential: Some(credential) })) if url.as_str() == TOKEN && *credential == aladdin()?, "{status}, with no `WWW-Authenticate`");
    Ok(())
}

#[rstest]
#[case::basic_challenge(anonymous_head, StatusCode::UNAUTHORIZED, &[("www-authenticate", r#"Basic realm="ghcr.io""#)])]
#[case::forbidden_manifest(anonymous_head, StatusCode::FORBIDDEN, &[])]
#[case::token_request_unauthorized(anonymous_token, StatusCode::UNAUTHORIZED, &[])]
#[case::token_request_forbidden(anonymous_token, StatusCode::FORBIDDEN, &[])]
#[case::manifest_under_the_token_unauthorized(anonymous_bearer, StatusCode::UNAUTHORIZED, &[])]
fn an_anonymous_refusal_with_no_credential_of_its_host_held_is_a_pull_that_host_signs(
    #[case] asked: fn(Url) -> Ask<'static>,
    #[case] status: StatusCode,
    #[case] headers: &[(&str, &str)],
) -> Result<(), Failure> {
    let (config, refused, ghcr) = (AuthConfig::default(), answer(status, headers, "")?, Registry::try_new("ghcr.io")?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &asked(Url::parse(TOKEN)?), &refused);
    assert_matches!(read, Ok(Next::Pull(Pull::Unauthorized { host })) if host == ghcr, "{status} under {headers:?}");
    Ok(())
}

#[test]
fn a_token_granted_to_the_held_credential_is_borne_under_that_credential() -> Result<(), Failure> {
    let (config, credential, granted) = (held()?, aladdin()?, answer(StatusCode::OK, &[], r#"{"token":"abc"}"#)?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &Ask::Token { url: Url::parse(TOKEN)?, credential: Some(&credential) }, &granted);
    assert_matches!(
        read,
        Ok(Next::Ask(Ask::Manifest { authorization: Some(Authorization::Bearer { token, url: _, credential: Some(signer) }) })) if token.expose_secret() == "abc" && *signer == aladdin()?,
        "a token the credential of `ghcr.io` was granted"
    );
    Ok(())
}

#[test]
fn a_manifest_read_under_the_held_credential_is_a_pull_signed_by_its_host() -> Result<(), Failure> {
    let (config, credential, reference) = (held()?, aladdin()?, TAGGED.parse::<Reference>()?);
    let stated = answer(StatusCode::OK, &[("docker-content-digest", DIGEST)], "")?;
    let want = Pull::Signed { digest: DIGEST.parse()?, signer: Signer { host: Registry::try_new("ghcr.io")?, credential: aladdin()? } };
    let bearer = Authorization::Bearer { token: SecretString::from("abc"), url: Url::parse(TOKEN)?, credential: Some(&credential) };
    let signed = [Ask::Manifest { authorization: Some(Authorization::Basic { credential: &credential }) }, Ask::Manifest { authorization: Some(bearer) }];
    for asked in &signed {
        assert_matches!(answered(&reference, &config, asked, &stated), Ok(Next::Pull(pull)) if pull == want, "{asked:?}");
    }
    Ok(())
}

#[rstest]
#[case::unauthorized(StatusCode::UNAUTHORIZED)]
#[case::forbidden(StatusCode::FORBIDDEN)]
fn a_held_credential_refused_ends_the_read_as_the_registry_s_own_answer(#[case] status: StatusCode) -> Result<(), Failure> {
    let (config, credential, reference) = (held()?, aladdin()?, TAGGED.parse::<Reference>()?);
    let refused = answer(status, &[("www-authenticate", r#"Basic realm="ghcr.io""#)], "")?;
    let bearer = Authorization::Bearer { token: SecretString::from("abc"), url: Url::parse(TOKEN)?, credential: Some(&credential) };
    let signed = [
        Ask::Token { url: Url::parse(TOKEN)?, credential: Some(&credential) },
        Ask::Manifest { authorization: Some(Authorization::Basic { credential: &credential }) },
        Ask::Manifest { authorization: Some(bearer) },
    ];
    for asked in &signed {
        assert_matches!(answered(&reference, &config, asked, &refused), Err(Unread::Status), "{status} to {asked:?}");
    }
    Ok(())
}

#[rstest]
#[case::a_manifest_its_registry_lacks(anonymous_head, StatusCode::NOT_FOUND)]
#[case::a_token_service_that_fails(anonymous_token, StatusCode::INTERNAL_SERVER_ERROR)]
#[case::a_manifest_lacking_under_the_token(anonymous_bearer, StatusCode::NOT_FOUND)]
fn an_answer_no_credential_would_change_is_the_registry_s_own(#[case] asked: fn(Url) -> Ask<'static>, #[case] status: StatusCode) -> Result<(), Failure> {
    let (config, answered_with) = (held()?, answer(status, &[], "")?);
    let read = answered(&TAGGED.parse::<Reference>()?, &config, &asked(Url::parse(TOKEN)?), &answered_with);
    assert_matches!(read, Err(Unread::Status), "{status}, with a credential of `ghcr.io` held");
    Ok(())
}
