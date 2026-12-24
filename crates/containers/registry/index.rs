use core::num::NonZero;
use std::collections::HashMap;
use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt, stream};
use oci_client::errors::OciDistributionError;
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

impl Manifest {
    pub(crate) fn media_type(&self) -> MediaType {
        match self {
            Self::Image(image) => image.media_type().clone().unwrap_or(MediaType::ImageManifest),
            Self::Index(index) => index.media_type.clone().unwrap_or(MediaType::ImageIndex),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Index {
    schema_version: u32,
    media_type: Option<MediaType>,
    artifact_type: Option<MediaType>,
    pub(crate) manifests: Vec<Indexed>,
}

#[derive(Deserialize)]
pub(crate) struct Indexed {
    #[serde(flatten)]
    pub(crate) descriptor: Descriptor,
    platform: Option<oci_client::manifest::Platform>,
}

pub(crate) struct Root {
    pub(crate) digest: Digest,
    pub(crate) bytes: Bytes,
    pub(crate) manifest: Manifest,
}

pub(crate) type Chunks = BoxStream<'static, Result<Bytes, OciDistributionError>>;

pub(crate) trait Content: Sync {
    fn manifest(&self, descriptor: &Descriptor) -> impl Future<Output = Result<(Bytes, Manifest), RegistryError>> + Send;

    fn blob(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
    pub config: Digest,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn variants(source: &impl Content, root: (Manifest, Digest), wanted: Option<&Platform>, bound: NonZero<usize>) -> Result<Vec<Variant>, RegistryError> {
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
                            && attested(&descriptor).is_none()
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
                    None => platforms::configured(&decode::<ImageConfiguration>(config.digest().as_ref(), &gather(source, &config).await?)?),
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
        read = stream::iter(pending)
            .map(async |(child, platform)| Ok::<_, RegistryError>((source.manifest(&child).await?.1, child.digest().clone(), platform)))
            .buffered(bound.get())
            .try_collect()
            .await?;
    }
    Ok(variants)
}

pub(crate) async fn gather(source: &impl Content, descriptor: &Descriptor) -> Result<Vec<u8>, RegistryError> {
    let gathered = source.blob(descriptor).await?.try_fold(Vec::new(), async |mut held, chunk| {
        held.extend_from_slice(&chunk);
        Ok(held)
    });
    gathered.await.map_err(|refused| RegistryError::Request { reference: descriptor.digest().to_string(), source: Box::new(refused) })
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

pub(crate) fn embedded(descriptor: &Descriptor) -> io::Result<Option<Vec<u8>>> {
    descriptor.data().as_deref().map(|data| BASE64_STANDARD.decode(data).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))).transpose()
}

pub(crate) fn attested(descriptor: &Descriptor) -> Option<&str> {
    let annotations = descriptor.annotations().as_ref()?;
    annotations.get("vnd.docker.reference.type").filter(|kind| *kind == "attestation-manifest").and_then(|_| annotations.get("vnd.docker.reference.digest")).map(String::as_str)
}
