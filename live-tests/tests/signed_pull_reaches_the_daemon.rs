use core::assert_matches;
use core::num::NonZero;
use std::env::{self, VarError};
use std::io;

use bollard::errors::Error;
use bollard::query_parameters::RemoveImageOptions;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::Digest;
use zirbana_docker::{Docker, DockerError, reached};
use zirbana_document::DOCKER_AUTH_CONFIG;
use zirbana_image::{AuthConfig, AuthConfigError, Authenticated, Image, ImageError, ImageSource, RegistryAuth, acquire, read_manifests};

use crate::support::endpoint::guested;

// --- [CONSTANTS] -----------------------------------------------------------------------

const REFERENCE: &str = "ghcr.io/bsamiee/zirbana-trial-private:1";

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Unpulled {
    #[error("`{DOCKER_AUTH_CONFIG}` is unset or no text, where it signs the read of `{REFERENCE}`")]
    Unset { source: VarError },
    #[error(transparent)]
    Config(#[from] AuthConfigError),
    #[error(transparent)]
    Reference(#[from] ParseError),
    #[error(transparent)]
    Digest(#[from] OciSpecError),
    #[error("the image could not be read or brought: {0:?}")]
    Images(NEVec<ImageError>),
    #[error("the registry answered `{REFERENCE}` with {answered:?}, where a read its host signs was wanted")]
    Unsigned { answered: Option<Box<Authenticated>> },
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Api(#[from] Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the refused auth config holds no credential")]
    Unheld,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::disallowed_methods, reason = "A registry's credential reaches a trial through `DOCKER_AUTH_CONFIG`, the variable the engine reads it from, which no argument of a test carries")]
async fn signed() -> Result<(Docker, String, Digest, RegistryAuth), Unpulled> {
    let config = env::var(DOCKER_AUTH_CONFIG).map_err(|source| Unpulled::Unset { source })?.parse::<AuthConfig>()?;
    let reference = REFERENCE.parse::<Reference>()?;
    let repository = format!("{}/{}", reference.registry(), reference.repository());
    let mut pulls = read_manifests([&reference], &config, NonZero::<usize>::MIN).await.map_err(Unpulled::Images)?;
    let docker = reached(&guested().await?)?;
    match pulls.remove(&reference) {
        Some(Authenticated::Signed { digest, signer }) => Ok((docker, repository, digest, signer)),
        answered @ (Some(Authenticated::Anonymous { digest: _ } | Authenticated::Unauthorized { host: _ }) | None) => Err(Unpulled::Unsigned { answered: answered.map(Box::new) }),
    }
}

#[tokio::test]
async fn a_signed_route_brings_a_private_image_at_its_digest() -> Result<(), Unpulled> {
    let (docker, repository, digest, signer) = signed().await?;
    let unpulled = async || match docker.remove_image(REFERENCE, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    };
    unpulled().await?;
    let route = ImageSource::Registry { reference: REFERENCE.to_owned(), signer: Some(signer) };
    acquire(&docker, &Image { name: REFERENCE.to_owned(), digest: digest.clone(), routes: nev![route] }).await.map_err(Unpulled::Images)?;
    let held = docker.inspect_image(REFERENCE).await?;
    unpulled().await?;
    let stated = held.repo_digests.iter().flatten().map(|written| written.parse::<Reference>()).collect::<Result<Vec<_>, _>>()?;
    let ours = stated.iter().filter(|reference| format!("{}/{}", reference.registry(), reference.repository()) == repository);
    let digests = ours.filter_map(Reference::digest).map(str::parse::<Digest>).collect::<Result<Vec<_>, _>>()?;
    assert!(digests.contains(&digest), "Docker holds `{REFERENCE}` at {digest}, the digest its host's signed read answered, among {:?}", held.repo_digests);
    Ok(())
}

#[tokio::test]
async fn a_signed_route_whose_token_is_refused_fails_naming_the_image() -> Result<(), Unpulled> {
    const UNHELD: &str = "ghcr.io/bsamiee/zirbana-trial-private:unheld";
    let (docker, _, digest, RegistryAuth { host, credential: _ }) = signed().await?;
    let held = r#"{"auths":{"ghcr.io":{"auth":"YnNhbWllZTpyZWZ1c2Vk"}}}"#.parse::<AuthConfig>()?;
    let refused = RegistryAuth { host, credential: held.auths.into_values().next().ok_or(Unpulled::Unheld)? };
    let route = ImageSource::Registry { reference: REFERENCE.to_owned(), signer: Some(refused) };
    let failed = acquire(&docker, &Image { name: UNHELD.to_owned(), digest, routes: nev![route] }).await;
    assert_matches!(
        &failed,
        Err(failures) if matches!(failures.split_first(), (ImageError::Registry { image, source: _ }, []) if image == REFERENCE),
        "a pull whose token the registry refuses fails as Docker's read of `{REFERENCE}`, and falls to no anonymous pull"
    );
    Ok(())
}
