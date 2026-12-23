use core::num::NonZero;
use std::collections::HashMap;

use futures::{StreamExt, TryStreamExt, stream};
use oci_client::manifest::{
    IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, ImageIndexEntry, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE,
    OciDescriptor, OciImageIndex, OciManifest,
};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, ImageConfiguration, Platform};

use crate::client::Client;
use crate::errors::{RegistryError, digest};
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) trait Manifests {
    fn subject(&self) -> String;

    async fn manifest(&self, digest: &Digest, size: i64) -> Result<OciManifest, RegistryError>;

    async fn configuration(&self, descriptor: &OciDescriptor) -> Result<Vec<u8>, RegistryError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
    pub config: Digest,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn publish_index(&self, reference: &Reference, index: OciImageIndex) -> Result<Digest, RegistryError> {
        let (client, auth) = self.authenticated(reference)?;
        let published = client.push_manifest_list(reference, &auth, index).await.map_err(|source| RegistryError::request(reference, source))?;
        digest(&reference.whole(), &published.digest)
    }
}

pub(crate) async fn variants(source: &impl Manifests, root: (OciManifest, Digest), wanted: Option<&Platform>, bound: NonZero<usize>) -> Result<Vec<Variant>, RegistryError> {
    let subject = source.subject();
    let runs = |platform: &Platform| platforms::is_runnable(platform) && wanted.is_none_or(|wanted| platforms::matches(platform, wanted));
    let mut visited = HashMap::from([(root.1.to_string(), vec![None])]);
    let mut enter = |digest: &str, platform: &Option<Platform>| {
        let seen = visited.entry(digest.to_owned()).or_default();
        let fresh = !seen.contains(platform);
        seen.extend(fresh.then(|| platform.clone()));
        fresh
    };
    let mut read = vec![(root.0, root.1, None)];
    let mut variants = Vec::new();
    while !read.is_empty() {
        let mut pending = Vec::new();
        let mut images = Vec::new();
        for (manifest, digest, inherited) in read {
            match manifest {
                OciManifest::Image(image) =>
                    images.extend((image.artifact_type.is_none() && matches!(image.config.media_type.as_str(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE)).then_some((
                        image.config,
                        digest,
                        inherited,
                    ))),
                OciManifest::ImageIndex(index) => {
                    let entries = index.manifests.into_iter().filter(|entry| entry.artifact_type.is_none() && !is_attestation(entry)).filter_map(|entry| {
                        let platform = entry.platform.map(platforms::described).or_else(|| inherited.clone());
                        let follows = match entry.media_type.as_str() {
                            OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE => true,
                            OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE => platform.as_ref().is_none_or(runs),
                            _ => false,
                        };
                        (follows && enter(&entry.digest, &platform)).then_some((entry.digest, entry.size, platform))
                    });
                    pending.extend(entries);
                }
            }
        }
        let configured = stream::iter(images)
            .map(async |(config, manifest, described)| {
                let platform = match described {
                    Some(platform) => platform,
                    None => platforms::configured(&decode::<ImageConfiguration>(&config.digest, &source.configuration(&config).await?)?),
                };
                runs(&platform).then(|| digest(&subject, &config.digest).map(|config| Variant { platform, manifest, config })).transpose()
            })
            .buffered(bound.get())
            .try_collect::<Vec<_>>()
            .await?;
        for variant in configured.into_iter().flatten() {
            if !variants.contains(&variant) {
                variants.push(variant);
            }
        }
        read = stream::iter(pending)
            .map(async |(child, size, platform)| {
                let child = digest(&subject, &child)?;
                Ok::<_, RegistryError>((source.manifest(&child, size).await?, child, platform))
            })
            .buffered(bound.get())
            .try_collect()
            .await?;
    }
    Ok(variants)
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

fn is_attestation(entry: &ImageIndexEntry) -> bool {
    entry.annotations.as_ref().and_then(|annotations| annotations.get("vnd.docker.reference.type")).is_some_and(|kind| kind == "attestation-manifest")
}
