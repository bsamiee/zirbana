use core::cmp::Ordering;
use core::future::ready;
use std::io;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, future, stream};
use hmac_sha256::Hash;
use itertools::Itertools;
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, IMAGE_MANIFEST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE, OCI_IMAGE_MEDIA_TYPE};
use oci_spec::image::{Descriptor, Digest, ImageIndex, ImageIndexBuilder, ImageManifest, MediaType, Platform, SCHEMA_VERSION, Sha256Digest};
use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_path_to_error::Track;

use crate::errors::RegistryError;
use crate::platforms;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Manifest {
    Image(Box<ImageManifest>),
    Index(Box<ImageIndex>),
}

impl Manifest {
    pub(crate) fn manifests(&self) -> &[Descriptor] {
        match self {
            Self::Image(_) => &[],
            Self::Index(index) => index.manifests(),
        }
    }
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
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Outline {
            media_type: Option<MediaType>,
            manifests: Option<IgnoredAny>,
        }
        let subject = digest.as_ref();
        let Outline { media_type, manifests } = decode_document(subject, &bytes)?;
        let manifest = if media_type.as_ref().map_or(manifests.is_some(), is_index) { Manifest::Index(decode_document(subject, &bytes)?) } else { Manifest::Image(decode_document(subject, &bytes)?) };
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
        children(index).map(|child| child.platform().clone().filter(|_| is_image(child.media_type()))).collect()
    }

    pub(crate) fn descriptor(&self) -> Result<Descriptor, RegistryError> { Ok(Descriptor::new(self.media_type(), u64::try_from(self.bytes.len()).map_err(io::Error::other)?, self.digest.clone())) }

    pub(crate) fn entries(&self, variants: &[Variant]) -> Result<Vec<Descriptor>, RegistryError> {
        match &self.manifest {
            Manifest::Index(index) => Ok(index.manifests().clone()),
            Manifest::Image(_) => {
                let mut entry = self.descriptor()?;
                entry.set_platform(variants.first().map(|variant| variant.platform.clone()));
                Ok(vec![entry])
            }
        }
    }
}

pub(crate) type Chunks = BoxStream<'static, Result<Bytes, RegistryError>>;

pub(crate) trait Content: Sync {
    fn stored(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Document, RegistryError>> + Send;

    fn stream(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send;

    fn manifest(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Document, RegistryError>> + Send {
        async {
            match embedded(descriptor) {
                Some(bytes) => Document::decode(descriptor.digest().clone(), bytes),
                None => self.stored(descriptor).await,
            }
        }
    }

    fn blob(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send {
        async {
            match embedded(descriptor) {
                Some(bytes) => Ok(stream::once(ready(Ok(bytes))).boxed()),
                None => self.stream(descriptor).await,
            }
        }
    }

    fn json<T: DeserializeOwned>(&self, descriptor: &Descriptor) -> impl Future<Output = Result<T, RegistryError>> + Send {
        async {
            let (expected, size) = (descriptor.digest(), usize::try_from(descriptor.size()).unwrap_or(usize::MAX));
            let stated = self.blob(descriptor).await?.scan(size, |left, chunk| {
                let is_wanted = *left > 0;
                *left = left.saturating_sub(chunk.as_ref().map_or(0, Bytes::len));
                ready(is_wanted.then_some(chunk))
            });
            let bytes = stated.map_ok(Vec::<u8>::from).try_concat().await?;
            let found = sha256(&bytes);
            (found == *expected).then_some(()).ok_or_else(|| RegistryError::Content { expected: expected.clone(), found })?;
            decode_document(expected.as_ref(), &bytes)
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

pub(crate) fn variants<'read>(source: &'read impl Content, document: &'read Document, described: Option<Platform>) -> BoxFuture<'read, Result<Vec<Variant>, RegistryError>> {
    async move {
        match &document.manifest {
            Manifest::Image(image) if image.artifact_type().is_none() && matches!(image.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                let platform = match described {
                    Some(platform) => platform,
                    None => source.json(image.config()).await?,
                };
                Ok(platforms::is_runnable(&platform).then(|| Variant { platform, manifest: document.digest.clone(), config: image.config().digest().clone() }).into_iter().collect())
            }
            Manifest::Image(_) => Ok(Vec::new()),
            Manifest::Index(index) => {
                let found = children(index).map(async |child| variants(source, &source.manifest(child).await?, child.platform().clone().or_else(|| described.clone())).await);
                Ok(all(found).await?.concat())
            }
        }
    }
    .boxed()
}

pub(crate) fn join(parts: impl IntoIterator<Item = (Vec<Descriptor>, Vec<Variant>)>) -> Result<Document, RegistryError> {
    let ordered = parts.into_iter().sorted_by_cached_key(|(_, held)| held.first().map(|variant| platforms::display(&variant.platform).to_string()));
    let (entries, found): (Vec<_>, Vec<_>) = ordered.unzip();
    let (entries, found) = (entries.into_iter().flatten().unique_by(|entry| entry.digest().to_string()).collect::<Vec<_>>(), found.concat());
    let repeated = found.iter().array_combinations().find(|[one, other]| one.manifest != other.manifest && platforms::compare(&one.platform, &other.platform) == Some(Ordering::Equal));
    repeated.map_or(Ok(()), |images| Err(RegistryError::repeated(images)))?;
    let index = ImageIndexBuilder::default().schema_version(SCHEMA_VERSION).media_type(MediaType::ImageIndex).manifests(entries).build().map_err(io::Error::other)?;
    Document::new(Manifest::Index(Box::new(index)))
}

fn children(index: &ImageIndex) -> impl Iterator<Item = &Descriptor> {
    index.manifests().iter().filter(|child| {
        let is_manifest = is_index(child.media_type()) || is_image(child.media_type());
        is_manifest && child.artifact_type().is_none() && child.platform().as_ref().is_none_or(platforms::is_runnable)
    })
}

pub(crate) fn is_index(media_type: &MediaType) -> bool { matches!(media_type.as_ref(), OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE) }

fn is_image(media_type: &MediaType) -> bool { matches!(media_type.as_ref(), OCI_IMAGE_MEDIA_TYPE | IMAGE_MANIFEST_MEDIA_TYPE) }

pub(crate) async fn all<T>(pending: impl IntoIterator<Item = impl Future<Output = Result<T, RegistryError>>>) -> Result<Vec<T>, RegistryError> { future::join_all(pending).await.into_iter().collect() }

pub(crate) fn select<'held>(variants: &'held [Variant], machine: &Platform) -> Result<&'held Variant, RegistryError> {
    let running = variants.iter().filter(|variant| platforms::compare(machine, &variant.platform).is_some_and(Ordering::is_ge));
    let best = running.reduce(|held, next| if platforms::compare(&next.platform, &held.platform) == Some(Ordering::Greater) { next } else { held });
    best.ok_or_else(|| RegistryError::platform(machine, variants))
}

pub fn decode<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let value = serde_path_to_error::deserialize(&mut json)?;
    json.end().map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source))?;
    Ok(value)
}

pub(crate) fn decode_document<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    decode(bytes).map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

pub(crate) fn attested(descriptor: &Descriptor) -> Option<&str> {
    let annotations = descriptor.annotations().as_ref()?;
    annotations.get("vnd.docker.reference.type").filter(|kind| *kind == "attestation-manifest").and_then(|_| annotations.get("vnd.docker.reference.digest")).map(String::as_str)
}

fn embedded(descriptor: &Descriptor) -> Option<Bytes> {
    let decoded = BASE64_STANDARD.decode(descriptor.data().as_deref()?).ok();
    decoded.filter(|bytes| sha256(bytes) == *descriptor.digest()).map(Bytes::from)
}

pub fn canonical_digest(value: &impl Serialize) -> serde_json::Result<Digest> { serde_jcs::to_vec(value).map(|bytes| sha256(&bytes)) }

#[must_use]
pub fn sha256(bytes: &[u8]) -> Digest { encoded(Hash::hash(bytes)) }

#[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
pub(crate) fn encoded(hash: [u8; 32]) -> Digest { hex::encode(hash).parse::<Sha256Digest>().expect("a SHA-256 digest").into() }
