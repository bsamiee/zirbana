use core::cmp::Ordering;
use core::iter;
use std::io;

use bytes::Bytes;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, Stream, TryStreamExt, future, stream};
use itertools::Itertools;
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE};
use oci_spec::distribution::Reference;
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
        let subject = digest.as_ref();
        let manifest = decode_specified(subject, &bytes).map(Manifest::Index).or_else(|_| decode_specified(subject, &bytes).map(Manifest::Image))?;
        Ok(Self { digest, bytes, manifest })
    }

    pub(crate) fn media_type(&self) -> MediaType {
        match &self.manifest {
            Manifest::Image(image) => image.media_type().clone().unwrap_or(MediaType::ImageManifest),
            Manifest::Index(index) => index.media_type().clone().unwrap_or(MediaType::ImageIndex),
        }
    }

    pub(crate) fn descriptor(&self) -> Descriptor { Descriptor::new(self.media_type(), self.bytes.len().try_into().unwrap_or(u64::MAX), self.digest.clone()) }
}

pub(crate) type Chunks = BoxStream<'static, Result<Bytes, RegistryError>>;

pub(crate) trait Content: Sync {
    fn reference(&self) -> Option<&Reference> { None }

    fn manifest(&self, id: &Digest) -> impl Future<Output = Result<Document, RegistryError>> + Send;

    fn blob(&self, id: &Digest) -> impl Future<Output = Result<Chunks, RegistryError>> + Send;

    fn referrers(&self, _subject: &Digest, _artifact_type: Option<&str>) -> impl Future<Output = Result<Vec<Descriptor>, RegistryError>> + Send { async { Ok(Vec::new()) } }

    fn bytes(&self, id: &Digest) -> impl Future<Output = Result<Vec<u8>, RegistryError>> + Send {
        async { verified(self.blob(id).await?, id.clone()).map_ok(Vec::<u8>::from).try_concat().await }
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
                let config = image.config().digest();
                vec![Variant { platform: decode_specified(config.as_ref(), &source.bytes(config).await?)?, manifest: document.digest.clone() }]
            }
            Manifest::Image(_) => Vec::new(),
            Manifest::Index(index) => {
                let children = index.manifests().iter().filter(|child| child.artifact_type().is_none()).map(async |child| match child.platform().clone() {
                    Some(platform) => Ok(vec![Variant { platform, manifest: child.digest().clone() }]),
                    None => variants(source, &source.manifest(child.digest()).await?).await,
                });
                all(children).await?.concat()
            }
        };
        let is_stated = |named: String| !matches!(named.as_str(), "" | "unknown");
        Ok(found.into_iter().filter(|Variant { platform, .. }| is_stated(platform.os().to_string()) && is_stated(platform.architecture().to_string())).collect())
    }
    .boxed()
}

pub(crate) fn join(parts: impl IntoIterator<Item = (Document, Vec<Variant>)>) -> Result<Document, RegistryError> {
    let ordered = parts.into_iter().sorted_by_cached_key(|(_, held)| held.first().map(|variant| platforms::display(&variant.platform).to_string()));
    let listed = ordered.map(|(document, held)| {
        let entries = match &document.manifest {
            Manifest::Index(index) => index.manifests().clone(),
            Manifest::Image(_) => {
                let mut entry = document.descriptor();
                entry.set_platform(held.first().map(|variant| variant.platform.clone()));
                vec![entry]
            }
        };
        (entries, held)
    });
    let (entries, found) = listed.unzip::<_, _, Vec<_>, Vec<_>>();
    let available = found.concat();
    let repeated = available.iter().array_combinations().find(|[one, other]| one.manifest != other.manifest && platforms::compare(&one.platform, &other.platform) == Some(Ordering::Equal));
    match repeated {
        Some([one, _]) => Err(RegistryError::Platform { required: Box::new(one.platform.clone()), available }),
        None => Document::index(entries.into_iter().flatten().unique_by(|entry| entry.digest().clone()).collect()),
    }
}

pub(crate) async fn all<T>(pending: impl IntoIterator<Item = impl Future<Output = Result<T, RegistryError>>>) -> Result<Vec<T>, RegistryError> { future::join_all(pending).await.into_iter().collect() }

pub(crate) fn verified(chunks: Chunks, expected: Digest) -> impl Stream<Item = Result<Bytes, RegistryError>> + Send {
    stream::try_unfold((chunks, Sha256::default(), expected), async |(mut rest, hash, named)| match rest.try_next().await? {
        Some(bytes) => Ok(Some((bytes.clone(), (rest, hash.chain(&bytes), named)))),
        None => match encoded(hash) {
            found if found == named => Ok(None),
            found => Err(RegistryError::Content { expected: named, found }),
        },
    })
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

pub(crate) fn decode_specified<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    let document = respelled(decode_document(subject, bytes)?, KEYS, FIELDS);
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
