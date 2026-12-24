use core::future::ready;
use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, future, stream};
use hmac_sha256::Hash;
use oci_client::errors::OciDistributionError;
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_spec::image::{Descriptor, Digest, ImageConfiguration, ImageIndex, ImageManifest, MediaType, Platform, Sha256Digest};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::errors::RegistryError;
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
pub(crate) enum Manifest {
    Image(Box<ImageManifest>),
    Index(Box<ImageIndex>),
}

pub(crate) struct Document {
    pub(crate) digest: Digest,
    pub(crate) bytes: Bytes,
    pub(crate) manifest: Manifest,
}

impl Document {
    pub(crate) fn new(manifest: Manifest) -> Result<Self, RegistryError> {
        let bytes = serde_jcs::to_vec(&manifest).map_err(io::Error::from)?;
        Ok(Self { digest: sha256(&bytes), bytes: bytes.into(), manifest })
    }

    pub(crate) fn decode(digest: Digest, bytes: Bytes) -> Result<Self, RegistryError> {
        let manifest = decode(digest.as_ref(), &bytes)?;
        Ok(Self { digest, bytes, manifest })
    }

    pub(crate) fn media_type(&self) -> MediaType {
        match &self.manifest {
            Manifest::Image(image) => image.media_type().clone().unwrap_or(MediaType::ImageManifest),
            Manifest::Index(index) => index.media_type().clone().unwrap_or(MediaType::ImageIndex),
        }
    }

    pub(crate) fn platforms(&self) -> Option<Vec<Platform>> {
        let Manifest::Index(index) = &self.manifest else { return None };
        children(index).map(|child| child.platform().clone().filter(|_| matches!(child.media_type().as_ref(), OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE))).collect()
    }

    pub(crate) fn descriptor(&self) -> Result<Descriptor, RegistryError> { Ok(Descriptor::new(self.media_type(), u64::try_from(self.bytes.len()).map_err(io::Error::other)?, self.digest.clone())) }
}

pub(crate) type Chunks = BoxStream<'static, Result<Bytes, OciDistributionError>>;

pub(crate) trait Content: Sync {
    fn stored(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Document, RegistryError>> + Send;

    fn stream(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send;

    fn manifest(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Document, RegistryError>> + Send {
        async {
            match embedded(descriptor)? {
                Some(bytes) => Document::decode(descriptor.digest().clone(), bytes),
                None => self.stored(descriptor).await,
            }
        }
    }

    fn blob(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send {
        async {
            match embedded(descriptor)? {
                Some(bytes) => Ok(stream::once(ready(Ok(bytes))).boxed()),
                None => self.stream(descriptor).await,
            }
        }
    }

    fn json<T: DeserializeOwned>(&self, descriptor: &Descriptor) -> impl Future<Output = Result<T, RegistryError>> + Send {
        async {
            let subject = descriptor.digest().as_ref();
            let gathered = self.blob(descriptor).await?.try_fold(Vec::new(), async |held, chunk| Ok([held.as_slice(), &chunk].concat()));
            decode(subject, &gathered.await.map_err(|refused| RegistryError::Request { reference: subject.to_owned(), source: Box::new(refused) })?)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
    pub config: Digest,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn variants(source: &impl Content, document: Document, described: Option<Platform>) -> BoxFuture<'_, Result<Vec<Variant>, RegistryError>> {
    async move {
        match document.manifest {
            Manifest::Image(image) if image.artifact_type().is_none() && matches!(image.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                let platform = match described {
                    Some(platform) => platform,
                    None => {
                        let configuration = source.json::<ImageConfiguration>(image.config()).await?;
                        platforms::new(configuration.os().clone(), configuration.architecture().clone(), configuration.variant().clone())
                    }
                };
                Ok(platforms::is_runnable(&platform).then(|| Variant { platform, manifest: document.digest, config: image.config().digest().clone() }).into_iter().collect())
            }
            Manifest::Image(_) => Ok(Vec::new()),
            Manifest::Index(index) => {
                let found = children(&index).map(async |child| variants(source, source.manifest(child).await?, child.platform().clone().or_else(|| described.clone())).await);
                Ok(all(found).await?.concat())
            }
        }
    }
    .boxed()
}

fn children(index: &ImageIndex) -> impl Iterator<Item = &Descriptor> {
    index.manifests().iter().filter(|child| {
        let typed = matches!(child.media_type().as_ref(), OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE | OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE);
        typed && child.artifact_type().is_none() && child.platform().as_ref().is_none_or(platforms::is_runnable)
    })
}

pub(crate) async fn all<T>(pending: impl IntoIterator<Item = impl Future<Output = Result<T, RegistryError>>>) -> Result<Vec<T>, RegistryError> { future::join_all(pending).await.into_iter().collect() }

pub(crate) fn select<'held>(variants: &'held [Variant], platform: &Platform) -> Result<&'held Variant, RegistryError> {
    let mut matching = variants.iter().filter(|variant| platforms::matches(&variant.platform, platform));
    let found = matching.next().filter(|found| matching.all(|other| other.manifest == found.manifest));
    found.ok_or_else(|| RegistryError::platform(platform, variants))
}

pub(crate) fn decode<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

pub(crate) fn attested(descriptor: &Descriptor) -> Option<&str> {
    let annotations = descriptor.annotations().as_ref()?;
    annotations.get("vnd.docker.reference.type").filter(|kind| *kind == "attestation-manifest").and_then(|_| annotations.get("vnd.docker.reference.digest")).map(String::as_str)
}

fn embedded(descriptor: &Descriptor) -> io::Result<Option<Bytes>> {
    let decoded = descriptor.data().as_deref().map(|data| BASE64_STANDARD.decode(data).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)));
    Ok(decoded.transpose()?.map(Bytes::from))
}

#[must_use]
pub fn sha256(bytes: &[u8]) -> Digest { encoded(Hash::hash(bytes)) }

#[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
pub(crate) fn encoded(hash: [u8; 32]) -> Digest { hex::encode(hash).parse::<Sha256Digest>().expect("a SHA-256 digest").into() }
