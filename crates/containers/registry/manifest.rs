use core::{cmp::Ordering, iter};
use std::io;

use bytes::Bytes;
use futures::{FutureExt, Stream, TryStreamExt, future, future::BoxFuture, stream, stream::BoxStream};
use itertools::{Either, Itertools};
use oci_client::manifest::{IMAGE_CONFIG_MEDIA_TYPE, IMAGE_DOCKER_CONFIG_MEDIA_TYPE};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Descriptor, Digest, ImageIndex, ImageManifest, MediaType, Os, Platform, Sha256Digest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use serde_path_to_error::Track;
use sha2::Sha256;
use sha2::digest::{FixedOutput, Update};

use crate::{errors::RegistryError, platforms};

// --- [VALUES] --------------------------------------------------------------------------

const RUST_FIELDS: [&str; 2] = ["os_version", "os_features"];
const OCI_FIELDS: [&str; 2] = ["os.version", "os.features"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(crate) enum Manifest {
    Image(Box<ImageManifest>),
    Index(Box<ImageIndex>),
}

#[derive(Debug)]
pub(crate) struct ManifestDocument {
    pub(crate) digest: Digest,
    pub(crate) bytes: Bytes,
    pub(crate) manifest: Manifest,
}

impl ManifestDocument {
    pub(crate) fn encode(manifest: Manifest) -> Result<Self, RegistryError> {
        let bytes = serde_json::to_value(&manifest).and_then(|document| serde_jcs::to_vec(&rename_platform_fields(document, RUST_FIELDS, OCI_FIELDS))).map_err(io::Error::from)?;
        Ok(Self { digest: sha256(&bytes), bytes: bytes.into(), manifest })
    }

    pub(crate) fn index(entries: Vec<Descriptor>) -> Result<Self, RegistryError> {
        let mut index = ImageIndex::default();
        index.set_media_type(Some(MediaType::ImageIndex)).set_manifests(entries);
        Self::encode(Manifest::Index(Box::new(index)))
    }

    pub(crate) fn decode(digest: Digest, bytes: Bytes) -> Result<Self, RegistryError> {
        let document = rename_platform_fields(decode_document(digest.as_ref(), &bytes)?, OCI_FIELDS, RUST_FIELDS);
        let manifest = match document.get("manifests") {
            Some(_) => serde_path_to_error::deserialize(document).map(Manifest::Index),
            None => serde_path_to_error::deserialize(document).map(Manifest::Image),
        }
        .map_err(|source| RegistryError::Decode { subject: digest.to_string(), source })?;
        Ok(Self { digest, bytes, manifest })
    }

    pub(crate) fn media_type(&self) -> MediaType {
        match &self.manifest {
            Manifest::Image(image) => image.media_type().clone().unwrap_or(MediaType::ImageManifest),
            Manifest::Index(index) => index.media_type().clone().unwrap_or(MediaType::ImageIndex),
        }
    }

    pub(crate) fn descriptor(&self) -> Descriptor { Descriptor::new(self.media_type(), self.bytes.len().try_into().unwrap_or(u64::MAX), self.digest.clone()) }

    pub(crate) fn variants<'read>(&'read self, source: &'read impl ContentSource) -> BoxFuture<'read, Result<Vec<Variant>, RegistryError>> {
        async move {
            let found = match &self.manifest {
                Manifest::Image(image) if image.artifact_type().is_none() && matches!(image.config().media_type().as_ref(), IMAGE_CONFIG_MEDIA_TYPE | IMAGE_DOCKER_CONFIG_MEDIA_TYPE) => {
                    let config = image.config().digest();
                    vec![Variant { platform: decode_oci(config.as_ref(), &source.bytes(config).await?)?, manifest: self.digest.clone() }]
                }
                Manifest::Image(_) => Vec::new(),
                Manifest::Index(index) => {
                    let children = index.manifests().iter().filter(|child| child.artifact_type().is_none()).map(async |child| match child.platform().clone() {
                        Some(platform) => Ok(vec![Variant { platform, manifest: child.digest().clone() }]),
                        None => source.manifest(child.digest()).await?.variants(source).await,
                    });
                    all(children).await?.into_iter().flatten().collect()
                }
            };
            let unknown = |name: &str| matches!(name, "" | "unknown");
            let stated = |Variant { platform, .. }: &Variant| !matches!(platform.os(), Os::Other(name) if unknown(name)) && !matches!(platform.architecture(), Arch::Other(name) if unknown(name));
            Ok(found.into_iter().filter(stated).collect())
        }
        .boxed()
    }

    pub(crate) fn join<'part>(parts: impl IntoIterator<Item = (&'part Self, &'part [Variant])>) -> Result<(Self, Vec<&'part Variant>), RegistryError> {
        let ordered = parts
            .into_iter()
            .sorted_by_cached_key(|&(document, variants)| (variants.first().map(|variant| platforms::display(&variant.platform).to_string()), document.digest.as_ref()))
            .collect::<Vec<_>>();
        let available = ordered.iter().flat_map(|(_, variants)| *variants).unique_by(|&variant| &variant.manifest).collect::<Vec<_>>();
        let conflict = available.iter().copied().array_combinations().find(|[first, second]| platforms::compare(&first.platform, &second.platform) == Some(Ordering::Equal));
        match conflict {
            Some([first, _]) => Err(RegistryError::Platform { required: Box::new(first.platform.clone()), available: available.into_iter().cloned().collect() }),
            None => {
                let entries = ordered.into_iter().flat_map(|(document, variants)| match &document.manifest {
                    Manifest::Index(index) => Either::Left(index.manifests().iter().cloned()),
                    Manifest::Image(_) => {
                        let mut entry = document.descriptor();
                        entry.set_platform(variants.first().map(|variant| variant.platform.clone()));
                        Either::Right(iter::once(entry))
                    }
                });
                Ok((Self::index(entries.unique_by(|entry| entry.digest().clone()).collect())?, available))
            }
        }
    }
}

pub(crate) type BlobStream = BoxStream<'static, Result<Bytes, RegistryError>>;

pub(crate) trait ContentSource: Sync {
    fn reference(&self) -> Option<&Reference> { None }

    fn manifest(&self, id: &Digest) -> impl Future<Output = Result<ManifestDocument, RegistryError>> + Send;

    fn blob(&self, id: &Digest) -> impl Future<Output = Result<BlobStream, RegistryError>> + Send;

    fn referrers(&self, _subject: &Digest, _artifact_type: Option<&str>) -> impl Future<Output = Result<Vec<Descriptor>, RegistryError>> + Send { async { Ok(Vec::new()) } }

    fn bytes(&self, id: &Digest) -> impl Future<Output = Result<Vec<u8>, RegistryError>> + Send { async { verified(self.blob(id).await?, id.clone()).map_ok(Vec::<u8>::from).try_concat().await } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn all<T>(pending: impl IntoIterator<Item = impl Future<Output = Result<T, RegistryError>>>) -> Result<Vec<T>, RegistryError> { future::join_all(pending).await.into_iter().collect() }

pub(crate) fn verified(chunks: BlobStream, expected: Digest) -> impl Stream<Item = Result<Bytes, RegistryError>> + Send {
    stream::try_unfold((chunks, Sha256::default(), expected), async |(mut rest, hash, named)| match rest.try_next().await? {
        Some(bytes) => {
            let hash = hash.chain(&bytes);
            Ok(Some((bytes, (rest, hash, named))))
        }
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

pub(crate) fn decode_oci<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    let document = rename_platform_fields(decode_document(subject, bytes)?, OCI_FIELDS, RUST_FIELDS);
    serde_path_to_error::deserialize(document).map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

fn rename_platform_fields(mut document: Value, source_keys: [&str; 2], destination_keys: [&str; 2]) -> Value {
    let rename = |fields: &mut serde_json::Map<String, Value>| {
        let removed = source_keys.map(|from| fields.remove(from));
        fields.extend(iter::zip(destination_keys, removed).filter_map(|(name, value)| value.map(|field| (name.to_owned(), field))));
    };
    match document.get_mut("manifests").and_then(Value::as_array_mut) {
        Some(entries) => entries.iter_mut().filter_map(|entry| entry.get_mut("platform")).filter_map(Value::as_object_mut).for_each(rename),
        None => document.as_object_mut().into_iter().for_each(rename),
    }
    document
}

pub fn canonical_digest(value: &impl Serialize) -> serde_json::Result<Digest> { serde_jcs::to_vec(value).map(|bytes| sha256(&bytes)) }

#[must_use]
pub fn sha256(bytes: &[u8]) -> Digest { encoded(Sha256::default().chain(bytes)) }

#[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
pub(crate) fn encoded(hash: Sha256) -> Digest { hex::encode(hash.finalize_fixed()).parse::<Sha256Digest>().expect("a SHA-256 digest").into() }
