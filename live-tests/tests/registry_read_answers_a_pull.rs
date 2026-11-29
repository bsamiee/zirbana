use core::assert_matches;
use core::num::NonZero;
use std::env::{self, VarError};
use std::io;

use bollard::auth::DockerCredentials;
use http_body_util::BodyExt as _;
use hyper::header::{ACCEPT, AUTHORIZATION, HeaderValue, ToStrError};
use hyper::{Request, StatusCode};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use nonempty_collections::NEVec;
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::Digest;
use rstest::rstest;
use secrecy::ExposeSecret as _;
use serde::Deserialize;
use zirbana_drivers::docker::reached;
use zirbana_drivers::registry::read;
use zirbana_drivers::{Call, DriverError};
use zirbana_planner::docker::{Pull, Signer};
use zirbana_types::{AuthConfig, AuthConfigError, DOCKER_AUTH_CONFIG, Refusal, Registry};

use crate::support::socket;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Unread {
    #[error(transparent)]
    Reference(#[from] ParseError),
    #[error(transparent)]
    Host(#[from] Refusal),
    #[error("`{DOCKER_AUTH_CONFIG}` is unset or no text, where it holds the credential a signed read sends")]
    Unset { source: VarError },
    #[error(transparent)]
    Config(#[from] AuthConfigError),
    #[error("`{DOCKER_AUTH_CONFIG}` holds no credential of `{host}`")]
    Uncredentialed { host: Registry },
    #[error("a registry could not be read: {0:?}")]
    Read(NEVec<DriverError>),
    #[error("the read of a reference no registry answers passed")]
    Passed,
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error("Docker read no digest of `{reference}`")]
    Undigested { reference: Reference },
    #[error(transparent)]
    Digest(#[from] OciSpecError),
    #[error(transparent)]
    Request(#[from] hyper::http::Error),
    #[error(transparent)]
    Sent(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Token(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Docker Hub answered no `{header}`")]
    Unstated { header: &'static str },
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::disallowed_methods, reason = "A registry's credential reaches a trial through `DOCKER_AUTH_CONFIG`, the variable the engine reads it from, which no argument of a test carries")]
fn configured() -> Result<AuthConfig, Unread> { Ok(env::var(DOCKER_AUTH_CONFIG).map_err(|source| Unread::Unset { source })?.parse::<AuthConfig>()?) }

#[tokio::test]
async fn a_public_image_at_docker_hub_is_read_anonymously_and_counts_against_no_pull_limit() -> Result<(), Unread> {
    #[derive(Deserialize)]
    struct Granted {
        token: String,
    }
    let client = Client::builder(TokioExecutor::new()).build::<_, String>(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    let limited = async || {
        let issuing = Request::get("https://auth.docker.io/token?service=registry.docker.io&scope=repository:ratelimitpreview/test:pull").body(String::new())?;
        let granted = client.request(issuing).await?.into_body().collect().await?.to_bytes();
        let Granted { token } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&granted))?;
        let accepted = [
            "application/vnd.oci.image.index.v1+json",
            "application/vnd.oci.image.manifest.v1+json",
            "application/vnd.docker.distribution.manifest.list.v2+json",
            "application/vnd.docker.distribution.manifest.v2+json",
        ];
        let asked = accepted.into_iter().fold(Request::head("https://registry-1.docker.io/v2/ratelimitpreview/test/manifests/latest"), |built, kind| built.header(ACCEPT, kind));
        let head = asked.header(AUTHORIZATION, format!("Bearer {token}")).body(String::new())?;
        let answer = client.request(head).await?;
        let stated = |header: &'static str| match answer.headers().get(header).map(HeaderValue::to_str) {
            Some(Ok(text)) => Ok(text.to_owned()),
            Some(Err(ToStrError { .. })) | None => Err(Unread::Unstated { header }),
        };
        Ok::<_, Unread>((stated("ratelimit-remaining")?, stated("docker-content-digest")?))
    };
    let reference = "ratelimitpreview/test:latest".parse::<Reference>()?;
    let (before, answered) = limited().await?;
    let pulls = read([&reference], &AuthConfig::default(), NonZero::<usize>::MIN).await.map_err(Unread::Read)?;
    let (after, _) = limited().await?;
    assert_eq!(pulls.get(&reference), Some(&Pull::Anonymous { digest: answered.parse::<Digest>()? }), "the digest Docker Hub answers a `HEAD` under an anonymous token, sent apart from the engine");
    assert_eq!(after, before, "a read of `HEAD`s and one token leaves Docker Hub's anonymous pull count where it stood");
    Ok(())
}

#[rstest]
#[case::ghcr_by_its_token("ghcr.io/containerd/busybox:1.36")]
#[case::quay_with_no_token("quay.io/prometheus/node-exporter:v1.8.2")]
#[tokio::test]
async fn a_public_image_is_read_anonymously_at_the_digest_docker_reads(#[case] written: &str) -> Result<(), Unread> {
    let reference = written.parse::<Reference>()?;
    let pulls = read([&reference], &AuthConfig::default(), NonZero::<usize>::MIN).await.map_err(Unread::Read)?;
    let docker = reached(&socket().await?).map_err(io::Error::other)?;
    let digest = docker.inspect_registry_image(written, None).await?.descriptor.digest.ok_or_else(|| Unread::Undigested { reference: reference.clone() })?.parse::<Digest>()?;
    assert_eq!(pulls.get(&reference), Some(&Pull::Anonymous { digest }), "{written}: the digest Docker's own read of its registry names");
    Ok(())
}

#[rstest]
#[case::private_at_ghcr("ghcr.io/bsamiee/zirbana-trial-private:1", "ghcr.io")]
#[case::private_at_docker_hub("docker.io/bsamiee/zirbana-trial-private:1", "docker.io")]
#[case::absent_at_docker_hub("docker.io/bsamiee/zirbana-trial-absent:1", "docker.io")]
#[tokio::test]
async fn a_repository_no_anonymous_read_reaches_is_one_its_host_signs(#[case] written: &str, #[case] host: &str) -> Result<(), Unread> {
    let reference = written.parse::<Reference>()?;
    let pulls = read([&reference], &AuthConfig::default(), NonZero::<usize>::MIN).await.map_err(Unread::Read)?;
    assert_eq!(pulls.get(&reference), Some(&Pull::Unauthorized { host: Registry::try_new(host)? }), "{written}: refused to an anonymous token, with no credential of {host} held");
    Ok(())
}

#[rstest]
#[case::at_ghcr("ghcr.io/bsamiee/zirbana-trial-private:1", "ghcr.io")]
#[case::at_docker_hub("docker.io/bsamiee/zirbana-trial-private:1", "docker.io")]
#[tokio::test]
async fn a_private_repository_is_read_signed_by_its_host(#[case] written: &str, #[case] host: &str) -> Result<(), Unread> {
    let (config, reference, registry) = (configured()?, written.parse::<Reference>()?, Registry::try_new(host)?);
    let credential = config.auths.get(&registry).cloned().ok_or_else(|| Unread::Uncredentialed { host: registry.clone() })?;
    let pulls = read([&reference], &config, NonZero::<usize>::MIN).await.map_err(Unread::Read)?;
    let docker = reached(&socket().await?).map_err(io::Error::other)?;
    let signed = DockerCredentials { username: Some(credential.user().to_owned()), password: Some(credential.token().expose_secret().to_owned()), ..DockerCredentials::default() };
    let digest = docker.inspect_registry_image(written, Some(signed)).await?.descriptor.digest.ok_or_else(|| Unread::Undigested { reference: reference.clone() })?.parse::<Digest>()?;
    assert_eq!(
        pulls.get(&reference),
        Some(&Pull::Signed { digest, signer: Signer { host: registry, credential } }),
        "{written}: refused anonymously, then read under the credential `DOCKER_AUTH_CONFIG` holds for {host}, at the digest Docker's own signed read names"
    );
    Ok(())
}

#[tokio::test]
async fn a_public_image_stays_anonymous_where_its_host_s_credential_is_held() -> Result<(), Unread> {
    const PUBLIC: &str = "ghcr.io/containerd/busybox:1.36";
    let (config, reference, registry) = (configured()?, PUBLIC.parse::<Reference>()?, Registry::try_new("ghcr.io")?);
    config.auths.contains_key(&registry).ok_or(Unread::Uncredentialed { host: registry })?;
    let pulls = read([&reference], &config, NonZero::<usize>::MIN).await.map_err(Unread::Read)?;
    let docker = reached(&socket().await?).map_err(io::Error::other)?;
    let digest = docker.inspect_registry_image(PUBLIC, None).await?.descriptor.digest.ok_or_else(|| Unread::Undigested { reference: reference.clone() })?.parse::<Digest>()?;
    assert_eq!(pulls.get(&reference), Some(&Pull::Anonymous { digest }), "{PUBLIC}: read with no credential, though `DOCKER_AUTH_CONFIG` holds one of its host");
    Ok(())
}

#[tokio::test]
async fn a_credential_its_registry_refuses_fails_the_read_as_the_registry_s_own_answer() -> Result<(), Unread> {
    const PRIVATE: &str = "ghcr.io/bsamiee/zirbana-trial-private:1";
    let reference = PRIVATE.parse::<Reference>()?;
    let config = r#"{"auths":{"ghcr.io":{"auth":"YnNhbWllZTp6aXJiYW5hLXRyaWFsLXJlZnVzZWQ="}}}"#.parse::<AuthConfig>()?;
    let failures = Vec::from(read([&reference], &config, NonZero::<usize>::MIN).await.err().ok_or(Unread::Passed)?);
    assert_matches!(
        &failures,
        [DriverError::Answered { call: Call::Manifest { reference: named }, status: StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, body: _ }] if named == PRIVATE,
        "{PRIVATE}: refused anonymously, then refused again under a token no account holds"
    );
    Ok(())
}

#[rstest]
#[case::a_tag_its_repository_lacks("alpine:zirbana-trial-absent", "the registry's read of `docker.io/library/alpine:zirbana-trial-absent` answered 404 Not Found")]
#[case::a_registry_no_name_reaches("zirbana-trial.invalid/busybox:1.37.0", "the registry's read of `zirbana-trial.invalid/busybox:1.37.0` was not answered")]
#[tokio::test]
async fn a_reference_its_registry_does_not_answer_fails_naming_it(#[case] written: &str, #[case] words: &str) -> Result<(), Unread> {
    let reference = written.parse::<Reference>()?;
    let failures = read([&reference], &AuthConfig::default(), NonZero::<usize>::MIN).await.err().ok_or(Unread::Passed)?;
    assert_eq!(failures.iter().map(ToString::to_string).collect::<Vec<_>>(), [words], "{written}: one failure, naming the reference with its registry");
    Ok(())
}
