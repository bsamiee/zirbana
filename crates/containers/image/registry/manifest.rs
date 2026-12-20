use core::num::NonZero;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::nev;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{
    IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE, OciManifest,
};
use oci_client::{Client, secrets};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Digest, ImageConfiguration, Os, Platform};
use secrecy::{ExposeSecret, SecretString};
use zirbana_document::literal;
use zirbana_document::error::{Refusal, Subject};
use zirbana_document::registry::{DOCKER_AUTH_CONFIG, Registry};
use zirbana_document::secret::Secret;

use crate::acquisition::{Image, RegistryAuth};
use crate::error::{Call, ImageError};
use crate::registry::AuthConfig;

#[derive(Debug)]
pub struct InspectedImage {
    pub image: Image,
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
    pub config: Digest,
}

impl InspectedImage {
    #[must_use]
    pub fn linux_architectures(&self) -> Vec<Arch> {
        self.variants
            .iter()
            .filter(|variant| variant.platform.os() == &Os::Linux)
            .map(|variant| variant.platform.architecture().clone())
            .unique_by(Arch::to_string)
            .sorted_by_cached_key(Arch::to_string)
            .collect()
    }
}

pub async fn inspect_images<'read>(
    references: impl IntoIterator<Item = &'read Reference>,
    held: Option<&SecretString>,
    bound: NonZero<usize>,
) -> HashMap<&'read Reference, Result<InspectedImage, ImageError>> {
    let references = references.into_iter().collect::<HashSet<_>>();
    if references.is_empty() {
        return HashMap::new();
    }
    let anonymous = &Client::default();
    let auth_config = &OnceLock::new();
    let authenticated = &OnceLock::new();
    let resolve = async |reference: &Reference| {
        let ((digest, variants), signer) = match inspect(anonymous, reference, &secrets::RegistryAuth::Anonymous).await {
            Ok(found) => (found, None),
            Err(ImageError::Manifest { source, .. }) if refused(&source) => {
                let host = Registry::from(reference);
                let decoded = auth_config.get_or_init(|| held.map_or_else(|| Ok(AuthConfig::default()), |text| text.expose_secret().parse::<AuthConfig>()));
                let config = decoded.as_ref().map_err(|invalid| ImageError::Unsigned { reference: reference.whole(), host: host.clone(), source: Box::new(invalid.clone()) })?;
                let credential = config.auths.get(&host).ok_or_else(|| {
                    let within = Box::new(Subject::Secret(Secret::Named(literal!(VariableName, DOCKER_AUTH_CONFIG))));
                    ImageError::Refused(nev![Refusal::Unresolved { subject: Subject::Image(reference.whole()), names: Subject::Registry(host.clone()), within }])
                })?;
                let auth = secrets::RegistryAuth::Basic(credential.user().to_owned(), credential.token().expose_secret().to_owned());
                let found = inspect(authenticated.get_or_init(Client::default), reference, &auth).await?;
                (found, Some(RegistryAuth { host, credential: credential.clone() }))
            }
            Err(failed) => return Err(failed),
        };
        Ok(InspectedImage { image: Image::pinned(reference, digest, signer), variants })
    };
    stream::iter(references).map(async |reference| (reference, resolve(reference).await)).buffer_unordered(bound.get()).collect().await
}

pub(crate) const fn refused(source: &OciDistributionError) -> bool {
    matches!(
        source,
        OciDistributionError::UnauthorizedError { .. }
            | OciDistributionError::AuthenticationFailure { status: 401 | 403, .. }
            | OciDistributionError::RegistryError { code: 401 | 403, .. }
            | OciDistributionError::ServerError { code: 401 | 403, .. }
    )
}

pub(super) async fn inspect(client: &Client, reference: &Reference, auth: &secrets::RegistryAuth) -> Result<(Digest, Vec<Variant>), ImageError> {
    let (manifest, digest) = client.pull_manifest(reference, auth).await.map_err(|source| ImageError::manifest(reference, source))?;
    let call = Call::Manifest { reference: reference.whole() };
    let mut visited = HashSet::from([digest.clone()]);
    let root = call.digest(reference.digest().map_or(digest, str::to_owned))?;
    let mut read = Some((manifest, root.clone(), None));
    let mut pending = Vec::new();
    let mut variants = Vec::new();
    while let Some((found, digest, described)) = read.take() {
        match found {
            OciManifest::Image(image) if matches!(image.config.media_type.as_str(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                let mut platform = Platform::default();
                match described {
                    Some(oci_client::manifest::Platform { architecture, os, os_version, os_features, variant, features }) => {
                        platform.set_architecture(architecture).set_os(os).set_os_version(os_version).set_os_features(os_features).set_variant(variant).set_features(features);
                    }
                    None => {
                        let mut bytes = Vec::new();
                        client.pull_blob(reference, &image.config, &mut bytes).await.map_err(|source| ImageError::manifest(reference, source))?;
                        let config = zirbana_document::wire::read::<ImageConfiguration>(&bytes)
                            .map_err(|source| ImageError::Undecoded { call: Call::Configuration { reference: reference.whole(), digest: image.config.digest.clone() }, source })?;
                        platform
                            .set_architecture(config.architecture().clone())
                            .set_os(config.os().clone())
                            .set_variant(config.variant().clone())
                            .set_os_version(config.os_version().clone())
                            .set_os_features(config.os_features().clone());
                    }
                }
                if runnable(platform.os(), platform.architecture()) {
                    variants.push(Variant { platform, manifest: digest, config: call.digest(image.config.digest)? });
                }
            }
            OciManifest::ImageIndex(index) =>
                for entry in index.manifests.into_iter().rev().filter(|entry| entry.artifact_type.is_none()) {
                    let follows = match entry.media_type.as_str() {
                        OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE => visited.insert(entry.digest.clone()),
                        OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE => entry.platform.as_ref().is_none_or(|platform| runnable(&platform.os, &platform.architecture)),
                        _ => false,
                    };
                    pending.extend(follows.then_some((entry.digest, entry.platform)));
                },
            OciManifest::Image(_) => {}
        }
        if let Some((child, platform)) = pending.pop() {
            let target = reference.clone_with_digest(child.clone());
            let (manifest, _) = client.pull_manifest(&target, auth).await.map_err(|source| ImageError::manifest(&target, source))?;
            read = Some((manifest, call.digest(child)?, platform));
        }
    }
    Ok((root, variants))
}

fn runnable(os: &Os, arch: &Arch) -> bool { !matches!(os, Os::Other(os) if os == "unknown") && !matches!(arch, Arch::Other(arch) if arch == "unknown") }
