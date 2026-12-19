use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::env::{self, VarError};
use std::io;

use bollard::auth::DockerCredentials;
use oci_client::errors::OciDistributionError;
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::{Arch, Digest, Os};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::error::Category;
use zirbana_docker::reached;
use zirbana_document::{DOCKER_AUTH_CONFIG, Refusal, Registry, Subject};
use zirbana_image::{AuthConfig, AuthConfigError, Call, ImageError, InspectedImage, RegistryAuth, inspect_images};

use crate::support::endpoint::docker_socket;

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
    #[error(transparent)]
    Read(#[from] ImageError),
    #[error("no result was returned for `{0}`")]
    Unobserved(Box<Reference>),
    #[error("the read of a reference no registry answers passed")]
    Passed,
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error("Docker read no digest of `{reference}`")]
    Undigested { reference: Reference },
    #[error(transparent)]
    Digest(#[from] OciSpecError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn configured() -> Result<SecretString, Unread> { Ok(SecretString::from(env::var(DOCKER_AUTH_CONFIG).map_err(|source| Unread::Unset { source })?)) }

async fn read(reference: &Reference, config: Option<&SecretString>) -> Result<Result<InspectedImage, ImageError>, Unread> {
    let mut observations = inspect_images([reference], config, NonZero::<usize>::MIN).await;
    observations.remove(reference).ok_or_else(|| Unread::Unobserved(Box::new(reference.clone())))
}

#[rstest]
#[case::ghcr_by_its_token("ghcr.io/containerd/busybox:1.36")]
#[case::quay_with_no_token("quay.io/prometheus/node-exporter:v1.8.2")]
#[tokio::test]
async fn a_public_image_is_read_anonymously_at_the_digest_docker_reads(#[case] written: &str) -> Result<(), Unread> {
    let reference = written.parse::<Reference>()?;
    let InspectedImage { image, architectures } = read(&reference, None).await??;
    let docker = reached(&docker_socket()?).map_err(io::Error::other)?;
    let stated = docker.inspect_registry_image(written, None).await?;
    let digest = stated.descriptor.digest.ok_or_else(|| Unread::Undigested { reference: reference.clone() })?.parse::<Digest>()?;
    assert_eq!(image.digest, digest, "{written}: the digest Docker's own read of its registry names");
    assert_eq!(image.source.signer, None, "{written}: read without a credential");
    let linux = Os::Linux.to_string();
    let stated = stated.platforms.into_iter().filter(|platform| platform.os.as_deref() == Some(linux.as_str())).filter_map(|platform| platform.architecture).collect::<BTreeSet<_>>();
    assert!(architectures.contains(&Arch::Amd64), "{written}: the published image runs on Linux amd64");
    if !stated.is_empty() {
        assert_eq!(architectures.iter().map(Arch::to_string).collect::<BTreeSet<_>>(), stated, "{written}: the Linux architectures Docker observes");
    }
    let pinned = reference.clone_with_digest(digest.to_string());
    let fixed = read(&pinned, None).await??;
    assert_eq!((fixed.image, fixed.architectures), (image, architectures), "{pinned}: inspection of a pinned reference resolves the same image and Linux architectures");
    Ok(())
}

#[rstest]
#[case::private_at_ghcr("ghcr.io/bsamiee/zirbana-trial-private:1", "ghcr.io")]
#[case::private_at_docker_hub("docker.io/bsamiee/zirbana-trial-private:1", "docker.io")]
#[case::absent_at_docker_hub("docker.io/bsamiee/zirbana-trial-absent:1", "docker.io")]
#[tokio::test]
async fn a_repository_no_anonymous_read_reaches_is_one_its_host_signs(#[case] written: &str, #[case] host: &str) -> Result<(), Unread> {
    let reference = written.parse::<Reference>()?;
    let found = read(&reference, None).await?;
    let registry = Registry::try_new(host)?;
    assert_matches!(
        found, Err(ImageError::Refused(refusals)) if matches!(refusals.split_first(), (Refusal::Unresolved { names: Subject::Registry(named), .. }, []) if *named == registry),
        "{written}: refused to an anonymous token, with no credential of {host} held"
    );
    Ok(())
}

#[rstest]
#[case::no_docker_auth_config(None)]
#[case::malformed_docker_auth_config(Some(r#"{"auths":{"ghcr.io":"Aladdin:open sesame"}}"#))]
#[tokio::test]
async fn an_unheld_credential_refuses_only_its_own_image(#[case] written: Option<&str>) -> Result<(), Unread> {
    let [public, hub, github] = ["busybox:1.37.0", "docker.io/bsamiee/zirbana-trial-private:1", "ghcr.io/bsamiee/zirbana-trial-private:1"].map(str::parse::<Reference>);
    let (public, hub, github) = (public?, hub?, github?);
    let config = written.map(SecretString::from);
    let mut observed = inspect_images([&github, &public, &hub], config.as_ref(), NonZero::<usize>::MIN).await;
    let image = observed.remove(&public).ok_or_else(|| Unread::Unobserved(Box::new(public.clone())))??.image;
    assert_eq!(image.source.signer, None, "the public image is resolved without a credential");
    for reference in [&hub, &github] {
        let failure = observed.remove(reference).ok_or_else(|| Unread::Unobserved(Box::new(reference.clone())))?.err().ok_or(Unread::Passed)?;
        let registry = Registry::from(reference);
        match written {
            None => assert_matches!(failure, ImageError::Refused(refusals) if matches!(refusals.split_first(), (
                Refusal::Unresolved { subject: Subject::Image(unresolved), names: Subject::Registry(host), .. }, []
            ) if *unresolved == reference.whole() && *host == registry)),
            Some(_) => assert_matches!(failure, ImageError::Unsigned { reference: unsigned, host, source } if unsigned == reference.whole() && host == registry
                && matches!(source.as_ref(), AuthConfigError::Unread { path, category: Category::Data } if path.to_string() == "auths.ghcr.io")),
        }
    }
    Ok(())
}

#[rstest]
#[case::at_ghcr("ghcr.io/bsamiee/zirbana-trial-private:1", "ghcr.io")]
#[case::at_docker_hub("docker.io/bsamiee/zirbana-trial-private:1", "docker.io")]
#[tokio::test]
async fn a_private_repository_is_read_signed_by_its_host(#[case] written: &str, #[case] host: &str) -> Result<(), Unread> {
    let (config, reference, registry) = (configured()?, written.parse::<Reference>()?, Registry::try_new(host)?);
    let credential = config.expose_secret().parse::<AuthConfig>()?.auths.remove(&registry).ok_or_else(|| Unread::Uncredentialed { host: registry.clone() })?;
    let image = read(&reference, Some(&config)).await??.image;
    let docker = reached(&docker_socket()?).map_err(io::Error::other)?;
    let signed = DockerCredentials { username: Some(credential.user().to_owned()), password: Some(credential.token().expose_secret().to_owned()), ..DockerCredentials::default() };
    let digest = docker.inspect_registry_image(written, Some(signed)).await?.descriptor.digest.ok_or_else(|| Unread::Undigested { reference: reference.clone() })?.parse::<Digest>()?;
    assert_eq!(image.digest, digest, "{written}: the digest Docker's own signed read names");
    assert_eq!(image.source.signer, Some(RegistryAuth { host: registry, credential }), "{written}: read under the credential held for {host}");
    Ok(())
}

#[tokio::test]
async fn a_public_image_stays_anonymous_where_its_host_s_credential_is_held() -> Result<(), Unread> {
    const PUBLIC: &str = "ghcr.io/containerd/busybox:1.36";
    let (config, reference, registry) = (configured()?, PUBLIC.parse::<Reference>()?, Registry::try_new("ghcr.io")?);
    config.expose_secret().parse::<AuthConfig>()?.auths.contains_key(&registry).ok_or(Unread::Uncredentialed { host: registry })?;
    let image = read(&reference, Some(&config)).await??.image;
    let docker = reached(&docker_socket()?).map_err(io::Error::other)?;
    let digest = docker.inspect_registry_image(PUBLIC, None).await?.descriptor.digest.ok_or_else(|| Unread::Undigested { reference: reference.clone() })?.parse::<Digest>()?;
    assert_eq!(image.digest, digest, "{PUBLIC}: the digest Docker's own read names");
    assert_eq!(image.source.signer, None, "{PUBLIC}: read anonymously while the host has a credential");
    Ok(())
}

#[tokio::test]
async fn a_credential_its_registry_refuses_fails_the_read_as_the_registry_s_own_answer() -> Result<(), Unread> {
    const PRIVATE: &str = "ghcr.io/bsamiee/zirbana-trial-private:1";
    let reference = PRIVATE.parse::<Reference>()?;
    let config = SecretString::from(r#"{"auths":{"ghcr.io":{"auth":"YnNhbWllZTp6aXJiYW5hLXRyaWFsLXJlZnVzZWQ="}}}"#);
    let failure = read(&reference, Some(&config)).await?.err().ok_or(Unread::Passed)?;
    assert_matches!(
        &failure,
        ImageError::Manifest { call: Call::Manifest { reference: named }, source } if named == PRIVATE && matches!(source.as_ref(),
            OciDistributionError::UnauthorizedError { .. }
            | OciDistributionError::AuthenticationFailure { status: 401 | 403, .. }
            | OciDistributionError::RegistryError { code: 401 | 403, .. }
            | OciDistributionError::ServerError { code: 401 | 403, .. }),
        "{PRIVATE}: refused anonymously, then refused again under a token no account holds"
    );
    Ok(())
}

#[rstest]
#[case::a_tag_its_repository_lacks("alpine:zirbana-trial-absent", "the registry's read of `docker.io/library/alpine:zirbana-trial-absent` failed")]
#[case::a_registry_no_name_reaches("zirbana-trial.invalid/busybox:1.37.0", "the registry's read of `zirbana-trial.invalid/busybox:1.37.0` got no whole answer")]
#[tokio::test]
async fn a_reference_its_registry_does_not_answer_fails_naming_it(#[case] written: &str, #[case] words: &str) -> Result<(), Unread> {
    let reference = written.parse::<Reference>()?;
    let failure = read(&reference, None).await?.err().ok_or(Unread::Passed)?;
    assert!(failure.to_string().starts_with(words), "{written}: {failure}");
    assert_matches!(
        failure,
        ImageError::Sent { .. } | ImageError::Manifest { source: deref!(OciDistributionError::RegistryError { code: 404, .. } | OciDistributionError::ServerError { code: 404, .. }), .. }
    );
    Ok(())
}
