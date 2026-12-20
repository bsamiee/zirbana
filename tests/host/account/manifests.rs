use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeSet, HashSet};
use std::io;

use futures::future::try_join_all;
use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_client::manifest::{IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OciManifest};
use oci_client::{Client, secrets};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, ImageConfiguration, Os, Platform};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::error::Category;
use tokio::time::timeout;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::names::VariableName;
use zirbana_document::registry::{DOCKER_AUTH_CONFIG, Registry};
use zirbana_document::secret::Secret;
use zirbana_image::acquisition::{Image, ImageSource, RegistryAuth};
use zirbana_image::{Call, ImageError};
use zirbana_image::registry::manifest::Variant;
use zirbana_image::registry::{self, AuthConfigError};

use super::{GHCR_PRIVATE, GHCR_REFUSED, HUB_PRIVATE, configured, credential};

// --- [FIXTURES] -------------------------------------------------------------------------

const GHCR_PUBLIC: &str = "ghcr.io/containerd/busybox:1.36";
const HUB_ABSENT: &str = "docker.io/bsamiee/zirbana-trial-absent:1";
const DEADLINE: Duration = Duration::from_secs(30);

async fn published(
    client: &Client,
    reference: &Reference,
    auth: &secrets::RegistryAuth,
    digest: &str,
    manifest: OciManifest,
) -> Result<Vec<Variant>, Box<dyn core::error::Error>> {
    match manifest {
        OciManifest::Image(image) => {
            let mut bytes = Vec::new();
            client.pull_blob(reference, &image.config, &mut bytes).await?;
            let config = serde_json::from_slice::<ImageConfiguration>(&bytes)?;
            let platform = Platform::default()
                .set_os(config.os().clone())
                .set_architecture(config.architecture().clone())
                .set_variant(config.variant().clone())
                .set_os_version(config.os_version().clone())
                .set_os_features(config.os_features().clone())
                .clone();
            Ok(vec![Variant { platform, manifest: digest.parse()?, config: image.config.digest.parse()? }])
        }
        OciManifest::ImageIndex(index) => {
            let linux = index.manifests.into_iter().filter_map(|entry| {
                let platform = entry.platform?;
                (platform.os == Os::Linux && entry.artifact_type.is_none() && matches!(entry.media_type.as_str(), OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE))
                    .then_some((entry.digest, platform))
            });
            try_join_all(linux.map(async |(digest, platform)| {
                let pinned = reference.clone_with_digest(digest.clone());
                let (child, _) = client.pull_image_manifest(&pinned, auth).await?;
                Ok::<_, Box<dyn core::error::Error>>(Variant {
                    platform: serde_json::from_value(serde_json::to_value(platform)?)?,
                    manifest: digest.parse()?,
                    config: child.config.digest.parse()?,
                })
            }))
            .await
        }
    }
}

// --- [MANIFESTS] ------------------------------------------------------------------------

#[rstest]
#[case::quay(&[("quay.io/prometheus/node-exporter:v1.8.2", false)])]
#[case::ghcr(&[(GHCR_PRIVATE, true), (GHCR_PUBLIC, false)])]
#[case::docker_hub(&[(HUB_PRIVATE, true)])]
#[tokio::test]
async fn registry_reads_pin_native_digests_and_record_only_required_signers(#[case] images: &[(&str, bool)]) -> Result<(), Box<dyn core::error::Error>> {
    let config = images.iter().any(|&(_, private)| private).then(configured).transpose()?;
    let registry = registry::Client::new(config.as_ref())?;
    for &(written, private) in images {
        let reference = written.parse::<Reference>()?;
        let host = Registry::try_from(&reference)?;
        let signer = config.as_ref().filter(|_| private).map(|config| credential(config, &host).map(|credential| RegistryAuth { host, credential })).transpose()?;
        let auth = signer.as_ref().map_or(secrets::RegistryAuth::Anonymous, |signer| signer.credential.oci());
        let client = Client::default();
        let (manifest, digest) = timeout(DEADLINE, client.pull_manifest(&reference, &auth)).await??;
        let pinned = Reference::with_digest(reference.registry().to_owned(), reference.repository().to_owned(), digest.clone());
        let mut native = timeout(DEADLINE, published(&client, &pinned, &auth, &digest, manifest)).await??;
        native.sort_unstable_by_key(|variant| variant.manifest.to_string());
        let linux = native.iter().map(|variant| variant.platform.architecture().to_string()).collect::<BTreeSet<_>>();
        assert!(!linux.is_empty(), "the registry published no runnable Linux platform for {written}");
        let image = Image { name: pinned.whole(), digest: digest.parse()?, source: ImageSource { reference: pinned.whole(), signer } };
        let requests = [&reference, &pinned];
        let mut observations = timeout(DEADLINE, registry.inspect_all(requests, NonZero::try_from(requests.len())?)).await?;
        assert_eq!(observations.keys().copied().collect::<HashSet<_>>(), HashSet::from(requests), "tag and digest observations for {written}");
        for request in requests {
            let mut found = observations.remove(request).ok_or_else(|| io::Error::other(format!("missing observation of {request}")))??;
            assert_eq!(found.image, image, "{request}");
            assert_eq!(found.linux_architectures().iter().map(Arch::to_string).collect::<Vec<_>>(), linux.iter().cloned().collect::<Vec<_>>(), "{request}");
            found.variants.retain(|variant| variant.platform.os() == &Os::Linux);
            found.variants.sort_unstable_by_key(|variant| variant.manifest.to_string());
            assert_eq!(found.variants, native, "{request}");
        }
        assert_eq!(timeout(DEADLINE, registry.fetch_digest(&reference)).await??, image.digest, "native root digest for {written}");
    }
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
    let registry = registry::Client::new(config.as_ref())?;
    let mut found = timeout(DEADLINE, registry.inspect_all(references, NonZero::try_from(references.len())?)).await?;
    assert_eq!(found.keys().copied().collect::<HashSet<_>>(), HashSet::from(references), "the manifest batch retained every request");

    let client = Client::default();
    let (_, digest) = timeout(DEADLINE, client.pull_manifest(&public, &secrets::RegistryAuth::Anonymous)).await??;
    let image = found.remove(&public).ok_or_else(|| io::Error::other(format!("missing observation of {public}")))??.image;
    let pinned = Reference::with_digest(public.registry().to_owned(), public.repository().to_owned(), digest.clone());
    assert_eq!(image, Image { name: pinned.whole(), digest: digest.parse()?, source: ImageSource { reference: pinned.whole(), signer: None } }, "{public}");

    let within = Box::new(Subject::Secret(Secret::Named(DOCKER_AUTH_CONFIG.parse::<VariableName>()?)));
    for (reference, result) in found {
        let host = Registry::try_from(reference)?;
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
    let registry = registry::Client::new(Some(&config))?;
    assert_matches!(timeout(DEADLINE, registry.inspect(&reference, None, NonZero::<usize>::MIN)).await?, Err(ImageError::Manifest { call: Call::Manifest { reference: named }, source })
        if named == GHCR_PRIVATE && matches!(source.as_ref(),
            OciDistributionError::UnauthorizedError { .. }
            | OciDistributionError::AuthenticationFailure { status: 401 | 403, .. }
            | OciDistributionError::RegistryError { code: 401 | 403, .. }
            | OciDistributionError::ServerError { code: 401 | 403, .. }), "{reference}"
    );
    Ok(())
}

#[tokio::test]
async fn an_absent_tag_and_an_unreachable_registry_keep_distinct_causes() -> Result<(), Box<dyn core::error::Error>> {
    let manifest = "alpine:zirbana-trial-absent".parse::<Reference>()?;
    let unreachable = "zirbana-trial.invalid/busybox:1.37.0".parse::<Reference>()?;
    let registry = registry::Client::new(None)?;
    let requests = [&manifest, &unreachable];
    let found = timeout(DEADLINE, registry.inspect_all(requests, NonZero::try_from(requests.len())?)).await?;
    assert_eq!(found.keys().copied().collect::<HashSet<_>>(), HashSet::from(requests), "missing tag and unreachable registry observations");
    assert_matches!(found.get(&manifest), Some(Err(ImageError::Manifest { call: Call::Manifest { reference }, source }))
        if reference == "docker.io/library/alpine:zirbana-trial-absent"
            && matches!(source.as_ref(), OciDistributionError::RegistryError { code: 404, envelope, .. }
                if envelope.errors.iter().any(|error| matches!(error.code, OciErrorCode::ManifestUnknown))), "{manifest}");
    assert_matches!(found.get(&unreachable), Some(Err(ImageError::Manifest { call: Call::Manifest { reference }, source }))
        if reference.as_str() == unreachable.whole()
            && matches!(source.as_ref(), OciDistributionError::RequestError(error)
                if error.is_connect() && error.url().and_then(|url| url.host_str()) == Some(unreachable.registry())), "{unreachable}");
    Ok(())
}
