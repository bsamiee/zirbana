use core::assert_matches;
use core::time::Duration;
use std::io;

use bollard::errors::Error;
use bollard::query_parameters::{CreateImageOptions, InspectImageOptions};
use futures::TryStreamExt;
use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use secrecy::ExposeSecret;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_document::registry::Registry;
use zirbana_image::acquisition::{RegistryAuth, acquire};
use zirbana_image::error::ImageError;
use zirbana_image::registry::AuthConfig;

use super::manifests::read;
use super::{GHCR_PRIVATE, GHCR_REFUSED, configured, docker_credentials};
use crate::support::endpoint::local_docker;

const DEADLINE: Duration = Duration::from_secs(90);

#[tokio::test]
async fn docker_holds_the_registry_digest_after_a_signed_pull() -> Result<(), Box<dyn core::error::Error>> {
    let reference = GHCR_PRIVATE.parse::<Reference>()?;
    let config = configured()?;
    let docker = local_docker().await?.with_request_timeout(DEADLINE);
    let registry = Registry::from(&reference);
    let credential = config.expose_secret().parse::<AuthConfig>()?.auths.remove(&registry).ok_or_else(|| io::Error::other(format!("no credential configured for {registry}")))?;
    let auth = docker_credentials(&credential);
    let digest = docker
        .inspect_registry_image(GHCR_PRIVATE, Some(auth.clone()))
        .await?
        .descriptor
        .digest
        .ok_or_else(|| io::Error::other(format!("Docker reported no registry digest for {reference}")))?
        .parse::<Digest>()?;
    let expected = format!("{}/{}@{digest}", reference.registry(), reference.repository());
    let image = read(&reference, Some(&config)).await??.image;
    let signed = Some(RegistryAuth { host: registry, credential });
    assert_eq!((&image.name, &image.source.reference, &image.digest, &image.source.signer), (&expected, &expected, &digest, &signed));

    let cached = docker.inspect_image(&expected, None::<InspectImageOptions>).await;
    match cached {
        Ok(_) => {
            let options = CreateImageOptions { from_image: Some(expected.clone()), ..CreateImageOptions::default() };
            let pulling = docker.create_image(Some(options), None, Some(auth)).try_collect::<Vec<_>>();
            let replies = timeout(DEADLINE, pulling).await??;
            let named = format!("Digest: {digest}");
            assert!(replies.iter().any(|reply| reply.status.as_deref() == Some(named.as_str())), "{expected}: Docker reported {replies:?}");
        }
        Err(Error::DockerResponseServerError { status_code: 404, .. }) => (),
        Err(other) => return Err(other.into()),
    }
    timeout(DEADLINE, acquire(&docker, &image)).await?.map_err(|failed| io::Error::other(format!("{failed:?}")))?;
    let held = docker.inspect_image(&expected, None::<InspectImageOptions>).await?;
    let found = held.repo_digests.into_iter().flatten().map(|entry| entry.parse::<Reference>()).collect::<Result<Vec<_>, _>>()?;
    assert!(found.iter().any(|entry| entry.whole() == expected), "{expected} missing from Docker's repository digests {found:?}");
    Ok(())
}

#[tokio::test]
async fn docker_preserves_the_registry_refusal_at_the_pinned_reference() -> Result<(), Box<dyn core::error::Error>> {
    let reference = GHCR_PRIVATE.parse::<Reference>()?;
    let config = configured()?;
    let docker = local_docker().await?.with_request_timeout(DEADLINE);
    let mut image = read(&reference, Some(&config)).await??.image;
    let host = Registry::from(&reference);
    let refused = GHCR_REFUSED.parse::<AuthConfig>()?.auths.remove(&host).ok_or_else(|| io::Error::other("the refusal fixture has no GHCR entry"))?;

    image.name = format!("zirbana-trial-{}:unheld", Uuid::new_v4().simple());
    image.source.signer = Some(RegistryAuth { host, credential: refused });
    let repository = format!("{}/{}", reference.registry(), reference.repository());
    let pinned = format!("{repository}@{}", image.digest);
    let denied = format!("pull access denied for {repository}, repository does not exist or may require 'docker login'");
    let failure = timeout(DEADLINE, acquire(&docker, &image)).await?;
    assert_matches!(failure, Err(failures) if matches!(failures.split_first(), (ImageError::Registry { image, source }, [])
        if image == &pinned && match source {
            Error::DockerResponseServerError { status_code: 401 | 403, .. } => true,
            Error::DockerResponseServerError { status_code: 404, message } => message == &denied,
            Error::DockerStreamError { error } => error == &denied
                || error.starts_with("unauthorized:")
                || error.starts_with("denied:")
                || error.ends_with(": unauthorized")
                || error.ends_with(": denied")
                || error.ends_with("401 Unauthorized")
                || error.ends_with("403 Forbidden"),
            _ => false,
        }), "{pinned}");
    Ok(())
}
