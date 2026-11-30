use core::assert_matches;
use core::num::NonZero;
use std::env::{self, VarError};
use std::io;

use bollard::errors::Error;
use bollard::query_parameters::RemoveImageOptions;
use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::{ParseError, Reference};
use oci_spec::image::Digest;
use zirbana_document::DOCKER_AUTH_CONFIG;
use zirbana_drivers::DriverError;
use zirbana_drivers::docker::{Docker, changed, reached};
use zirbana_drivers::registry::read;
use zirbana_planner::docker::{Change, Image, Pull, Route, Signer};
use zirbana_types::{AuthConfig, AuthConfigError};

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
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("the registry answered `{REFERENCE}` with {answered:?}, where a read its host signs was wanted")]
    Unsigned { answered: Option<Box<Pull>> },
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Docker(#[from] Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("the refused auth config holds no credential")]
    Unheld,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::disallowed_methods, reason = "A registry's credential reaches a trial through `DOCKER_AUTH_CONFIG`, the variable the engine reads it from, which no argument of a test carries")]
async fn signed() -> Result<(Docker, String, Digest, Signer), Unpulled> {
    let config = env::var(DOCKER_AUTH_CONFIG).map_err(|source| Unpulled::Unset { source })?.parse::<AuthConfig>()?;
    let reference = REFERENCE.parse::<Reference>()?;
    let repository = format!("{}/{}", reference.registry(), reference.repository());
    let mut pulls = read([&reference], &config, NonZero::<usize>::MIN).await.map_err(Unpulled::Drivers)?;
    let docker = reached(&guested().await?)?;
    match pulls.remove(&reference) {
        Some(Pull::Signed { digest, signer }) => Ok((docker, repository, digest, signer)),
        answered @ (Some(Pull::Anonymous { digest: _ } | Pull::Unauthorized { host: _ }) | None) => Err(Unpulled::Unsigned { answered: answered.map(Box::new) }),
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
    let route = Route::Registry { reference: REFERENCE.to_owned(), signer: Some(signer) };
    Box::pin(changed(&docker, Change::Pull(Image { name: REFERENCE.to_owned(), digest: digest.clone(), routes: nev![route] }))).await.map_err(Unpulled::Drivers)?;
    let held = docker.inspect_image(REFERENCE).await?;
    unpulled().await?;
    let named = format!("{repository}@{digest}");
    assert!(held.repo_digests.iter().flatten().any(|stated| *stated == named), "Docker holds `{REFERENCE}` at `{named}`, the digest its host's signed read answered, among {:?}", held.repo_digests);
    Ok(())
}

#[tokio::test]
async fn a_signed_route_whose_token_is_refused_fails_naming_the_image() -> Result<(), Unpulled> {
    const UNHELD: &str = "ghcr.io/bsamiee/zirbana-trial-private:unheld";
    let (docker, _, digest, Signer { host, credential: _ }) = signed().await?;
    let held = r#"{"auths":{"ghcr.io":{"auth":"YnNhbWllZTpyZWZ1c2Vk"}}}"#.parse::<AuthConfig>()?;
    let refused = Signer { host, credential: held.auths.into_values().next().ok_or(Unpulled::Unheld)? };
    let route = Route::Registry { reference: REFERENCE.to_owned(), signer: Some(refused) };
    let failed = Box::pin(changed(&docker, Change::Pull(Image { name: UNHELD.to_owned(), digest, routes: nev![route] }))).await;
    assert_matches!(
        &failed,
        Err(failures) if matches!(failures.split_first(), (DriverError::Registry { image, source: _ }, []) if image == REFERENCE),
        "a pull whose token the registry refuses fails as Docker's read of `{REFERENCE}`, and falls to no anonymous pull"
    );
    Ok(())
}
