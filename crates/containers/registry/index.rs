use core::cmp::Ordering;
use core::iter;
use std::io;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, TryStreamExt, future};
use itertools::Itertools;
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE, IMAGE_MANIFEST_LIST_MEDIA_TYPE, OCI_IMAGE_INDEX_MEDIA_TYPE};
use oci_spec::image::{Descriptor, Digest, ImageIndex, ImageManifest, MediaType, Platform, Sha256Digest};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_path_to_error::Track;
use sha2::Sha256;
use sha2::digest::{FixedOutput, Update};

use crate::errors::RegistryError;
use crate::platforms;

// --- [VALUES] --------------------------------------------------------------------------

const FIELDS: [&str; 2] = ["os_version", "os_features"];
const KEYS: [&str; 2] = ["os.version", "os.features"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum Manifest {
    Image(Box<ImageManifest>),
    Index(Box<ImageIndex>),
}

#[derive(Debug, Clone)]
pub(crate) struct Document {
    pub(crate) digest: Digest,
    pub(crate) bytes: Bytes,
    pub(crate) manifest: Manifest,
}

impl Document {
    pub(crate) fn new(manifest: Manifest) -> Result<Self, RegistryError> {
        let bytes = serde_json::to_value(&manifest).and_then(|document| serde_jcs::to_vec(&respelled(document, FIELDS, KEYS))).map_err(io::Error::from)?;
        Ok(Self { digest: sha256(&bytes), bytes: bytes.into(), manifest })
    }

    pub(crate) fn index(entries: Vec<Descriptor>) -> Result<Self, RegistryError> {
        let mut index = ImageIndex::default();
        index.set_media_type(Some(MediaType::ImageIndex)).set_manifests(entries);
        Self::new(Manifest::Index(Box::new(index)))
    }

    pub(crate) fn decode(digest: Digest, bytes: Bytes) -> Result<Self, RegistryError> {
        let (subject, document) = (digest.as_ref(), respelled(decode_document(digest.as_ref(), &bytes)?, KEYS, FIELDS));
        let manifest = typed(subject, &document).map(Manifest::Index).or_else(|_| typed(subject, &document).map(Manifest::Image))?;
        Ok(Self { digest, bytes, manifest })
    }

    pub(crate) fn media_type(&self) -> MediaType {
        match &self.manifest {
            Manifest::Image(image) => image.media_type().clone().unwrap_or(MediaType::ImageManifest),
            Manifest::Index(index) => index.media_type().clone().unwrap_or(MediaType::ImageIndex),
        }
    }

    pub(crate) fn descriptor(&self) -> Result<Descriptor, RegistryError> { Ok(Descriptor::new(self.media_type(), u64::try_from(self.bytes.len()).map_err(io::Error::other)?, self.digest.clone())) }
}

pub(crate) type Chunks = BoxStream<'static, Result<Bytes, RegistryError>>;

pub(crate) trait Content: Sync {
    fn manifest(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Document, RegistryError>> + Send;

    fn blob(&self, descriptor: &Descriptor) -> impl Future<Output = Result<Chunks, RegistryError>> + Send;

    fn referrers(&self, _subject: &Digest, _artifact_type: Option<&str>) -> impl Future<Output = Result<Vec<Descriptor>, RegistryError>> + Send { async { Ok(Vec::new()) } }

    fn json<T: DeserializeOwned>(&self, descriptor: &Descriptor) -> impl Future<Output = Result<T, RegistryError>> + Send {
        async {
            let bytes = self.blob(descriptor).await?.map_ok(Vec::<u8>::from).try_concat().await?;
            let (expected, found) = (descriptor.digest(), sha256(&bytes));
            if found == *expected { decode_document(expected.as_ref(), &bytes) } else { Err(RegistryError::Content { expected: expected.clone(), found }) }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn variants<'read>(source: &'read impl Content, document: &'read Document) -> BoxFuture<'read, Result<Vec<Variant>, RegistryError>> {
    async move {
        let found = match &document.manifest {
            Manifest::Image(image) if image.artifact_type().is_none() && matches!(image.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                let configuration = respelled(source.json(image.config()).await?, KEYS, FIELDS);
                vec![Variant { platform: typed(image.config().digest().as_ref(), &configuration)?, manifest: document.digest.clone() }]
            }
            Manifest::Image(_) => Vec::new(),
            Manifest::Index(index) => {
                let children = index.manifests().iter().filter(|child| child.artifact_type().is_none()).map(async |child| match child.platform().clone() {
                    Some(platform) => Ok(vec![Variant { platform, manifest: child.digest().clone() }]),
                    None => variants(source, &source.manifest(child).await?).await,
                });
                all(children).await?.concat()
            }
        };
        Ok(found.into_iter().filter(|variant| platforms::is_runnable(&variant.platform)).collect())
    }
    .boxed()
}

pub(crate) fn join(parts: impl IntoIterator<Item = (Document, Vec<Variant>)>) -> Result<Document, RegistryError> {
    let ordered = parts.into_iter().sorted_by_cached_key(|(_, held)| held.first().map(|variant| platforms::display(&variant.platform).to_string()));
    let listed = ordered.map(|(document, held)| {
        let entries = match &document.manifest {
            Manifest::Index(index) => index.manifests().clone(),
            Manifest::Image(_) => {
                let mut entry = document.descriptor()?;
                entry.set_platform(held.first().map(|variant| variant.platform.clone()));
                vec![entry]
            }
        };
        Ok((entries, held))
    });
    let (entries, found) = listed.collect::<Result<(Vec<_>, Vec<_>), RegistryError>>()?;
    let (entries, found) = (entries.into_iter().flatten().unique_by(|entry| entry.digest().to_string()).collect::<Vec<_>>(), found.concat());
    let repeated = found.iter().array_combinations().find(|[one, other]| one.manifest != other.manifest && platforms::compare(&one.platform, &other.platform) == Some(Ordering::Equal));
    repeated.map_or(Ok(()), |[one, _]| Err(RegistryError::platform(&one.platform, &found)))?;
    Document::index(entries)
}

pub(crate) fn is_index(media_type: &MediaType) -> bool { matches!(media_type.as_ref(), OCI_IMAGE_INDEX_MEDIA_TYPE | IMAGE_MANIFEST_LIST_MEDIA_TYPE) }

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

fn typed<'de, T: Deserialize<'de>>(subject: &str, document: &'de Value) -> Result<T, RegistryError> {
    serde_path_to_error::deserialize(document).map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

fn respelled(mut document: Value, from: [&str; 2], to: [&str; 2]) -> Value {
    let platforms = match document.get_mut("manifests").and_then(Value::as_array_mut) {
        Some(entries) => entries.iter_mut().filter_map(|entry| entry.get_mut("platform")).collect(),
        None => vec![&mut document],
    };
    for platform in platforms.into_iter().filter_map(Value::as_object_mut) {
        let moved = iter::zip(from, to).filter_map(|(from, to)| Some((to.to_owned(), platform.remove(from)?))).collect::<Vec<_>>();
        platform.extend(moved);
    }
    document
}

pub fn canonical_digest(value: &impl Serialize) -> serde_json::Result<Digest> { serde_jcs::to_vec(value).map(|bytes| sha256(&bytes)) }

#[must_use]
pub fn sha256(bytes: &[u8]) -> Digest { encoded(Sha256::default().chain(bytes)) }

#[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
pub(crate) fn encoded(hash: Sha256) -> Digest { hex::encode(hash.finalize_fixed()).parse::<Sha256Digest>().expect("a SHA-256 digest").into() }
