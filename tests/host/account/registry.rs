use core::assert_matches;
use core::time::Duration;
use std::io;

use bollard::errors::Error;
use bollard::query_parameters::InspectImageOptions;
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_document::registry::Registry;
use zirbana_image::acquisition::{Image, ImageSource, RegistryAuth, acquire};
use zirbana_image::ImageError;

use super::{GHCR_PRIVATE, GHCR_REFUSED, configured, credential};
use crate::support::endpoint::local_docker;

const DEADLINE: Duration = Duration::from_secs(90);

#[tokio::test]
async fn docker_pulls_the_pinned_repository_with_the_selected_registry_credential() -> Result<(), Box<dyn core::error::Error>> {
    let reference = GHCR_PRIVATE.parse::<Reference>()?;
    let docker = local_docker().await?.with_request_timeout(DEADLINE);
    let host = Registry::try_from(&reference)?;
    let allowed = credential(&configured()?, &host)?;
    let refused = credential(&SecretString::from(GHCR_REFUSED), &host)?;
    let repository = format!("{}/{}", reference.registry(), reference.repository());
    let digest = docker
        .inspect_registry_image(GHCR_PRIVATE, Some(allowed.docker()))
        .await?
        .descriptor
        .digest
        .ok_or_else(|| io::Error::other(format!("Docker reported no registry digest for {reference}")))?
        .parse()?;
    let pinned = format!("{repository}@{digest}");
    let source = |credential| ImageSource { reference: pinned.clone(), signer: Some(RegistryAuth { host: host.clone(), credential }) };
    let unheld = Image { name: format!("zirbana-trial-{}:unheld", Uuid::new_v4().simple()), digest, source: source(refused) };
    let denied = format!("pull access denied for {repository}, repository does not exist or may require 'docker login'");
    let failure = timeout(DEADLINE, acquire(&docker, &unheld)).await?;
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

    let signed = Image { source: source(allowed), ..unheld };
    let pulled = timeout(DEADLINE, acquire(&docker, &signed)).await?;
    assert_matches!(pulled, Err(failures) if matches!(failures.split_first(), (ImageError::Moved { image, digest }, [])
        if image == &pinned && digest == &signed.digest), "the pull from {pinned} finished, leaving the unrelated lookup name absent");

    let held = docker.inspect_image(&pinned, None::<InspectImageOptions>).await?;
    assert_matches!(held.repo_digests, Some(found) if found.contains(&pinned), "Docker's repository digests for {pinned}");
    let acquired = Image { name: pinned, ..signed };
    timeout(DEADLINE, acquire(&docker, &acquired)).await?.map_err(|failed| io::Error::other(format!("{failed:?}")))?;
    Ok(())
}
