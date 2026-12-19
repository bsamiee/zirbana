use core::assert_matches;
use core::num::NonZero;
use std::env::{self, VarError};
use std::io;

use bollard::errors::Error;
use bollard::query_parameters::{InspectImageOptions, RemoveImageOptions};
use nonempty_collections::NEVec;
use oci_spec::OciSpecError;
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::Digest;
use secrecy::SecretString;
use zirbana_docker::{Docker, DockerError, reached};
use zirbana_document::DOCKER_AUTH_CONFIG;
use zirbana_image::{AuthConfig, AuthConfigError, Image, ImageError, ImageSource, RegistryAuth, acquire, inspect_images};

use crate::support::endpoint::docker_socket;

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
    Unsigned { answered: Option<Box<Image>> },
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

async fn signed() -> Result<(Docker, String, Image), Unpulled> {
    let config = SecretString::from(env::var(DOCKER_AUTH_CONFIG).map_err(|source| Unpulled::Unset { source })?);
    let reference = REFERENCE.parse::<Reference>()?;
    let repository = format!("{}/{}", reference.registry(), reference.repository());
    let mut pulls = inspect_images([&reference], Some(&config), NonZero::<usize>::MIN).await;
    let found = pulls.remove(&reference).transpose().map_err(|error| Unpulled::Images(NEVec::new(error)))?.map(|found| found.image);
    let docker = reached(&docker_socket()?)?;
    match found {
        Some(image) if image.source.signer.is_some() => Ok((docker, repository, image)),
        answered => Err(Unpulled::Unsigned { answered: answered.map(Box::new) }),
    }
}

#[tokio::test]
async fn a_signed_route_brings_a_private_image_at_its_digest() -> Result<(), Unpulled> {
    let (docker, repository, image) = signed().await?;
    let expected = format!("{repository}@{}", image.digest);
    let unpulled = async || match docker.remove_image(&expected, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    };
    unpulled().await?;
    let pulled = async {
        acquire(&docker, &image).await.map_err(Unpulled::Images)?;
        Ok::<_, Unpulled>(docker.inspect_image(&expected, None::<InspectImageOptions>).await?)
    }
    .await;
    unpulled().await?;
    let held = pulled?;
    let stated = held.repo_digests.iter().flatten().map(|written| written.parse::<Reference>()).collect::<Result<Vec<_>, _>>()?;
    let ours = stated.iter().filter(|reference| format!("{}/{}", reference.registry(), reference.repository()) == repository);
    let digests = ours.filter_map(Reference::digest).map(str::parse::<Digest>).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(image.name, expected, "a mutable declaration becomes a digest-qualified pull and container selector");
    assert!(digests.contains(&image.digest), "Docker holds `{expected}`, the digest its host's signed read answered, among {:?}", held.repo_digests);
    Ok(())
}

#[tokio::test]
async fn a_signed_route_whose_token_is_refused_fails_naming_the_image() -> Result<(), Unpulled> {
    const UNHELD: &str = "ghcr.io/bsamiee/zirbana-trial-private:unheld";
    let (docker, _, Image { digest, source, .. }) = signed().await?;
    let RegistryAuth { host, credential: _ } = source.signer.ok_or(Unpulled::Unheld)?;
    let held = r#"{"auths":{"ghcr.io":{"auth":"YnNhbWllZTpyZWZ1c2Vk"}}}"#.parse::<AuthConfig>()?;
    let refused = RegistryAuth { host, credential: held.auths.into_values().next().ok_or(Unpulled::Unheld)? };
    let route = ImageSource { reference: REFERENCE.to_owned(), signer: Some(refused) };
    let failed = acquire(&docker, &Image { name: UNHELD.to_owned(), digest, source: route }).await;
    assert_matches!(
        &failed,
        Err(failures) if matches!(failures.split_first(), (ImageError::Registry { image, source: _ }, []) if image == REFERENCE),
        "a pull whose token the registry refuses fails as Docker's read of `{REFERENCE}`, and falls to no anonymous pull"
    );
    Ok(())
}
