use core::num::NonZero;
use std::collections::HashMap;
use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use futures::{StreamExt, TryStreamExt, stream};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_spec::image::{Descriptor, Digest, ImageConfiguration, ImageManifest, MediaType, Platform, SCHEMA_VERSION};
use serde::Deserialize;

use crate::errors::RegistryError;
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Manifest {
    Image(Box<ImageManifest>),
    Index(Index),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Index {
    schema_version: u32,
    #[cfg(feature = "layout")]
    pub(crate) media_type: Option<MediaType>,
    artifact_type: Option<MediaType>,
    pub(crate) manifests: Vec<Indexed>,
}

#[derive(Deserialize)]
pub(crate) struct Indexed {
    #[serde(flatten)]
    pub(crate) descriptor: Descriptor,
    platform: Option<oci_client::manifest::Platform>,
}

pub(crate) trait Manifests {
    async fn manifest(&self, descriptor: &Descriptor) -> Result<Manifest, RegistryError>;

    async fn configuration(&self, descriptor: &Descriptor) -> Result<Vec<u8>, RegistryError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
    pub config: Digest,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn variants(source: &impl Manifests, root: (Manifest, Digest), wanted: Option<&Platform>, bound: NonZero<usize>) -> Result<Vec<Variant>, RegistryError> {
    let runs = |platform: &Platform| platforms::is_runnable(platform) && wanted.is_none_or(|wanted| platforms::matches(platform, wanted));
    let mut visited = HashMap::from([(root.1.clone(), vec![None])]);
    let mut enter = |digest: &Digest, platform: &Option<Platform>| {
        let seen = visited.entry(digest.clone()).or_default();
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
                Manifest::Image(image)
                    if image.schema_version() == SCHEMA_VERSION
                        && image.artifact_type().is_none()
                        && matches!(image.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) =>
                    images.push((image.config().clone(), digest, inherited)),
                Manifest::Index(index) if index.schema_version == SCHEMA_VERSION && index.artifact_type.is_none() => {
                    let entries = index.manifests.into_iter().filter_map(|Indexed { descriptor, platform }| {
                        let platform = platform.map(platforms::described).or_else(|| inherited.clone());
                        let follows = descriptor.artifact_type().is_none()
                            && !is_attestation(&descriptor)
                            && match descriptor.media_type().as_ref() {
                                OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE => platform.as_ref().is_none_or(platforms::is_runnable),
                                OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE => platform.as_ref().is_none_or(runs),
                                _ => false,
                            };
                        (follows && enter(descriptor.digest(), &platform)).then_some((descriptor, platform))
                    });
                    pending.extend(entries);
                }
                Manifest::Image(_) | Manifest::Index(_) => (),
            }
        }
        let configured = stream::iter(images)
            .map(async |(config, manifest, described)| {
                let platform = match described {
                    Some(platform) => platform,
                    None => {
                        let bytes = match embedded(&config)? {
                            Some(bytes) => bytes,
                            None => source.configuration(&config).await?,
                        };
                        platforms::configured(&decode::<ImageConfiguration>(config.digest().as_ref(), &bytes)?)
                    }
                };
                Ok::<_, RegistryError>(runs(&platform).then(|| Variant { platform, manifest, config: config.digest().clone() }))
            })
            .buffered(bound.get())
            .try_collect::<Vec<_>>()
            .await?;
        for variant in configured.into_iter().flatten() {
            if !variants.contains(&variant) {
                variants.push(variant);
            }
        }
        read =
            stream::iter(pending).map(async |(child, platform)| Ok::<_, RegistryError>((source.manifest(&child).await?, child.digest().clone(), platform))).buffered(bound.get()).try_collect().await?;
    }
    Ok(variants)
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

pub(crate) fn embedded(descriptor: &Descriptor) -> io::Result<Option<Vec<u8>>> {
    descriptor.data().as_deref().map(|data| BASE64_STANDARD.decode(data).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))).transpose()
}

fn is_attestation(descriptor: &Descriptor) -> bool {
    descriptor.annotations().as_ref().and_then(|annotations| annotations.get("vnd.docker.reference.type")).is_some_and(|kind| kind == "attestation-manifest")
}
