use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeSet, HashSet};
use std::io;

use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::manifest::OCI_IMAGE_MEDIA_TYPE;
use oci_client::{Client, secrets};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, ImageConfiguration, Os};
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use serde_json::error::Category;
use tokio::time::timeout;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::names::VariableName;
use zirbana_document::registry::{DOCKER_AUTH_CONFIG, Registry};
use zirbana_document::secret::Secret;
use zirbana_image::acquisition::{Image, ImageSource, RegistryAuth};
use zirbana_image::error::{Call, ImageError};
use zirbana_image::registry::manifest::{InspectedImage, inspect_images};
use zirbana_image::registry::{AuthConfig, AuthConfigError};

use super::{GHCR_PRIVATE, GHCR_REFUSED, HUB_PRIVATE, configured, docker_credentials};
use crate::support::endpoint::local_docker;

// --- [FIXTURES] -------------------------------------------------------------------------

const GHCR_PUBLIC: &str = "ghcr.io/containerd/busybox:1.36";
const HUB_ABSENT: &str = "docker.io/bsamiee/zirbana-trial-absent:1";
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy)]
enum Access {
    Anonymous,
    WithCredential,
    RequiresCredential,
}

pub(super) async fn read(reference: &Reference, config: Option<&SecretString>) -> Result<Result<InspectedImage, ImageError>, Box<dyn core::error::Error>> {
    let mut found = timeout(DEADLINE, inspect_images([reference], config, NonZero::<usize>::MIN)).await?;
    Ok(found.remove(reference).ok_or_else(|| io::Error::other(format!("missing observation of {reference}")))?)
}

// --- [MANIFESTS] ------------------------------------------------------------------------

#[rstest]
#[case::quay_without_credentials("quay.io/prometheus/node-exporter:v1.8.2", Access::Anonymous)]
#[case::ghcr_with_unused_credentials(GHCR_PUBLIC, Access::WithCredential)]
#[case::ghcr_private(GHCR_PRIVATE, Access::RequiresCredential)]
#[case::hub_private(HUB_PRIVATE, Access::RequiresCredential)]
#[tokio::test]
async fn a_registry_read_pins_the_native_digest_and_signs_only_when_required(#[case] written: &str, #[case] access: Access) -> Result<(), Box<dyn core::error::Error>> {
    let reference = written.parse::<Reference>()?;
    let registry = Registry::from(&reference);
    let config = match access {
        Access::Anonymous => None,
        Access::WithCredential | Access::RequiresCredential => Some(configured()?),
    };
    let credential = config
        .as_ref()
        .map(|config| {
            config
                .expose_secret()
                .parse::<AuthConfig>()?
                .auths
                .remove(&registry)
                .ok_or_else(|| io::Error::other(format!("{DOCKER_AUTH_CONFIG} has no entry for {registry}")))
                .map_err(Box::<dyn core::error::Error>::from)
        })
        .transpose()?;
    let signer = match access {
        Access::WithCredential | Access::Anonymous => None,
        Access::RequiresCredential => credential.map(|credential| RegistryAuth { host: registry, credential }),
    };
    let docker = local_docker().await?.with_request_timeout(DEADLINE);
    let stated = docker.inspect_registry_image(written, signer.as_ref().map(|signer| docker_credentials(&signer.credential))).await?;
    let digest = stated.descriptor.digest.ok_or_else(|| io::Error::other(format!("Docker reported no digest for {written}")))?.parse::<Digest>()?;
    let expected = format!("{}/{}@{digest}", reference.registry(), reference.repository());
    let pinned = expected.parse::<Reference>()?;
    let linux = match (stated.descriptor.media_type.as_deref(), stated.platforms.as_slice()) {
        (Some(OCI_IMAGE_MEDIA_TYPE), []) => {
            let auth = signer
                .as_ref()
                .map_or(secrets::RegistryAuth::Anonymous, |signer| secrets::RegistryAuth::Basic(signer.credential.user().to_owned(), signer.credential.token().expose_secret().to_owned()));
            let client = Client::default();
            let (_, _, config) = timeout(DEADLINE, client.pull_manifest_and_config(&pinned, &auth)).await??;
            let platform = serde_json::from_str::<ImageConfiguration>(&config)?;
            (platform.os() == &Os::Linux).then(|| platform.architecture().to_string()).into_iter().collect::<BTreeSet<_>>()
        }
        (_, platforms) => platforms
            .iter()
            .filter_map(|platform| match (platform.os.as_deref(), platform.architecture.as_deref()) {
                (Some("linux"), Some(architecture)) => Some(Arch::from(architecture).to_string()),
                _ => None,
            })
            .collect(),
    };
    let image = Image { name: expected.clone(), digest, source: ImageSource { reference: expected.clone(), signer } };
    let (tagged, fixed) = tokio::join!(read(&reference, config.as_ref()), read(&pinned, config.as_ref()));
    let (tagged, fixed) = (tagged??, fixed??);
    assert_eq!((&tagged.image, &fixed.image), (&image, &image), "{written}");
    assert!(!linux.is_empty(), "the registry published no runnable Linux platform for {written}");
    assert_eq!(tagged.linux_architectures().iter().map(Arch::to_string).collect::<BTreeSet<_>>(), linux, "{written}");
    assert_eq!(fixed.variants, tagged.variants, "{expected}");
    Ok(())
}

#[rstest]
#[case::unconfigured(None)]
#[case::malformed(Some(r#"{"auths":{"ghcr.io":"not a Docker auth entry"}}"#))]
#[tokio::test]
async fn a_batch_keeps_its_public_read_when_private_reads_cannot_be_signed(#[case] written: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let [public, github, hub, absent] = [GHCR_PUBLIC, GHCR_PRIVATE, HUB_PRIVATE, HUB_ABSENT].map(str::parse::<Reference>);
    let (public, github, hub, absent) = (public?, github?, hub?, absent?);
    let references = [&github, &public, &hub, &absent];
    let config = written.map(SecretString::from);
    let mut found = timeout(DEADLINE, inspect_images(references, config.as_ref(), NonZero::try_from(references.len())?)).await?;
    assert_eq!(found.keys().copied().collect::<HashSet<_>>(), HashSet::from(references));

    let docker = local_docker().await?.with_request_timeout(DEADLINE);
    let digest = docker.inspect_registry_image(GHCR_PUBLIC, None).await?.descriptor.digest.ok_or_else(|| io::Error::other(format!("Docker reported no digest for {public}")))?.parse::<Digest>()?;
    let image = &found.remove(&public).ok_or_else(|| io::Error::other(format!("missing observation of {public}")))??.image;
    assert_eq!((&image.digest, &image.source.signer), (&digest, &None), "{public}");

    let within = Box::new(Subject::Secret(Secret::Named(DOCKER_AUTH_CONFIG.parse::<VariableName>()?)));
    for (reference, result) in found {
        let host = Registry::from(reference);
        let reference = reference.whole();
        match written {
            None => {
                let expected = Refusal::Unresolved { subject: Subject::Image(reference.clone()), names: Subject::Registry(host), within: within.clone() };
                assert_matches!(result, Err(ImageError::Refused(refusals)) if matches!(refusals.split_first(), (found, []) if *found == expected), "{reference}");
            }
            Some(_) => assert_matches!(result, Err(ImageError::Unsigned { reference: named, host: named_host, source })
                if named == reference && named_host == host
                    && matches!(source.as_ref(), AuthConfigError::Unread { path, category: Category::Data } if path.to_string() == "auths.ghcr.io"),
                "{reference}"),
        }
    }
    Ok(())
}

#[tokio::test]
async fn the_registry_refusal_of_a_supplied_credential_survives_inspection() -> Result<(), Box<dyn core::error::Error>> {
    let reference = GHCR_PRIVATE.parse::<Reference>()?;
    let config = SecretString::from(GHCR_REFUSED);
    assert_matches!(read(&reference, Some(&config)).await?, Err(ImageError::Manifest { call: Call::Manifest { reference: named }, source })
        if named == GHCR_PRIVATE && matches!(source.as_ref(),
            OciDistributionError::UnauthorizedError { .. }
            | OciDistributionError::AuthenticationFailure { status: 401 | 403, .. }
            | OciDistributionError::RegistryError { code: 401 | 403, .. }
            | OciDistributionError::ServerError { code: 401 | 403, .. })
    );
    Ok(())
}

#[tokio::test]
async fn an_absent_tag_and_an_unreachable_registry_keep_distinct_causes() -> Result<(), Box<dyn core::error::Error>> {
    let manifest = "alpine:zirbana-trial-absent".parse::<Reference>()?;
    let unreachable = "zirbana-trial.invalid/busybox:1.37.0".parse::<Reference>()?;
    let (missing, disconnected) = tokio::join!(read(&manifest, None), read(&unreachable, None));
    assert_matches!(missing?, Err(ImageError::Manifest { call: Call::Manifest { reference }, source })
        if reference == "docker.io/library/alpine:zirbana-trial-absent"
            && matches!(source.as_ref(), OciDistributionError::RegistryError { code: 404, envelope, .. }
                if envelope.errors.iter().any(|error| matches!(error.code, OciErrorCode::ManifestUnknown))));
    assert_matches!(disconnected?, Err(ImageError::Sent { call: Call::Manifest { reference }, source })
        if reference == unreachable.whole() && source.is_connect());
    Ok(())
}
