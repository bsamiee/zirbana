use core::{cmp::Ordering, iter};
use std::{collections::BTreeMap, io};

use bytes::Bytes;
use itertools::{Either, Itertools};
use oci_spec::image::{Descriptor, Digest, ImageIndex, ImageManifest, MediaType, Platform, Sha256Digest};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use serde_path_to_error::Track;
use sha2::Sha256;
use sha2::digest::{FixedOutput, Update};

use crate::{errors::RegistryError, platforms};

// --- [VALUES] --------------------------------------------------------------------------

const RUST_FIELDS: [&str; 2] = ["os_version", "os_features"];
const OCI_FIELDS: [&str; 2] = ["os.version", "os.features"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub(crate) enum Manifest {
    Image(Box<ImageManifest>),
    Index(Box<ImageIndex>),
}

impl Manifest {
    pub(crate) fn children(&self) -> &[Descriptor] {
        match self {
            Self::Image(_) => &[],
            Self::Index(index) => index.manifests(),
        }
    }

    pub(crate) fn subject(&self) -> Option<&Digest> {
        match self {
            Self::Image(image) => image.subject().as_ref(),
            Self::Index(index) => index.subject().as_ref(),
        }
        .map(Descriptor::digest)
    }

    pub(crate) fn blobs(&self) -> impl Iterator<Item = &Descriptor> {
        match self {
            Self::Image(image) => Either::Left(iter::once(image.config()).chain(image.layers())),
            Self::Index(_) => Either::Right(iter::empty()),
        }
    }

    pub(crate) fn named(&self) -> impl Iterator<Item = &Digest> { self.children().iter().map(Descriptor::digest).chain(self.subject()) }

    pub(crate) fn annotations(&self) -> BTreeMap<String, String> {
        match self {
            Self::Image(image) => image.annotations(),
            Self::Index(index) => index.annotations(),
        }
        .iter()
        .flatten()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Document {
    pub(crate) digest: Digest,
    pub(crate) bytes: Bytes,
    pub(crate) manifest: Manifest,
}

impl Document {
    pub(crate) fn encode(manifest: Manifest) -> Result<Self, RegistryError> {
        let bytes = serde_json::to_value(&manifest).and_then(|document| serde_jcs::to_vec(&rename_platform_fields(document, RUST_FIELDS, OCI_FIELDS))).map_err(io::Error::from)?;
        Ok(Self { digest: sha256(&bytes), bytes: bytes.into(), manifest })
    }

    pub(crate) fn index(entries: Vec<Descriptor>, annotations: BTreeMap<String, String>) -> Result<Self, RegistryError> {
        let mut index = ImageIndex::default();
        index.set_media_type(Some(MediaType::ImageIndex)).set_manifests(entries).set_annotations((!annotations.is_empty()).then(|| annotations.into_iter().collect()));
        Self::encode(Manifest::Index(Box::new(index)))
    }

    #[cfg(feature = "layout")]
    pub(crate) fn annotated(self, annotations: BTreeMap<String, String>) -> Result<Self, RegistryError> {
        let annotations = Some(self.manifest.annotations().into_iter().chain(annotations).collect());
        let mut manifest = self.manifest;
        match &mut manifest {
            Manifest::Image(image) => _ = image.set_annotations(annotations),
            Manifest::Index(index) => _ = index.set_annotations(annotations),
        }
        Self::encode(manifest)
    }

    pub(crate) fn decode(digest: Digest, bytes: Bytes) -> Result<Self, RegistryError> {
        let document = rename_platform_fields(decode(digest.as_ref(), &bytes)?, OCI_FIELDS, RUST_FIELDS);
        let manifest = match document.get("manifests") {
            Some(_) => serde_path_to_error::deserialize(document).map(Manifest::Index),
            None => serde_path_to_error::deserialize(document).map(Manifest::Image),
        }
        .map_err(|source| RegistryError::Decode { subject: digest.to_string(), source })?;
        Ok(Self { digest, bytes, manifest })
    }

    pub(crate) fn image(self) -> Result<Box<ImageManifest>, RegistryError> {
        match self.manifest {
            Manifest::Image(image) => Ok(image),
            Manifest::Index(_) => Err(RegistryError::Artifact { image: self.digest.to_string() }),
        }
    }

    pub(crate) fn media_type(&self) -> MediaType {
        match &self.manifest {
            Manifest::Image(image) => image.media_type().clone().unwrap_or(MediaType::ImageManifest),
            Manifest::Index(index) => index.media_type().clone().unwrap_or(MediaType::ImageIndex),
        }
    }

    pub(crate) fn descriptor(&self) -> Descriptor { Descriptor::new(self.media_type(), self.bytes.len().try_into().unwrap_or(u64::MAX), self.digest.clone()) }

    pub(crate) fn join<'part>(parts: impl IntoIterator<Item = (&'part Self, &'part [Variant])>, annotations: BTreeMap<String, String>) -> Result<(Self, Vec<&'part Variant>), RegistryError> {
        let ordered = parts
            .into_iter()
            .sorted_by_cached_key(|&(document, variants)| (variants.first().map(|variant| platforms::display(&variant.platform).to_string()), document.digest.as_ref()))
            .collect::<Vec<_>>();
        let available = ordered.iter().flat_map(|(_, variants)| *variants).unique_by(|&variant| &variant.manifest).collect::<Vec<_>>();
        let conflict = available.iter().copied().array_combinations().find(|[first, second]| platforms::compare(&first.platform, &second.platform) == Some(Ordering::Equal));
        match conflict {
            Some([first, _]) => Err(RegistryError::DuplicatePlatform { platform: Box::new(first.platform.clone()) }),
            None => {
                let entries = ordered.into_iter().flat_map(|(document, variants)| match &document.manifest {
                    Manifest::Index(index) => Either::Left(index.manifests().iter().cloned()),
                    Manifest::Image(_) => {
                        let mut entry = document.descriptor();
                        entry.set_platform(variants.first().map(|variant| variant.platform.clone()));
                        Either::Right(iter::once(entry))
                    }
                });
                Ok((Self::index(entries.unique_by(|entry| entry.digest().clone()).collect(), annotations)?, available))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub platform: Platform,
    pub manifest: Digest,
}

impl Variant {
    pub(crate) fn best<'offered>(variants: &'offered [Self], machine: &Platform) -> Result<&'offered Self, RegistryError> {
        let running = variants.iter().filter(|variant| platforms::runs(machine, &variant.platform));
        let best = running.max_by(|one, other| platforms::compare(&one.platform, &other.platform).unwrap_or(Ordering::Equal));
        best.ok_or_else(|| RegistryError::Platform { required: Box::new(machine.clone()), available: variants.iter().map(|variant| variant.platform.clone()).collect() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn decode<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let whole = serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source)));
    whole.map_err(|source| RegistryError::Decode { subject: subject.to_owned(), source })
}

pub(crate) fn decode_oci<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    let document = rename_platform_fields(decode(subject, bytes)?, OCI_FIELDS, RUST_FIELDS);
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

#[must_use]
pub fn sha256(bytes: &[u8]) -> Digest { encoded(Sha256::default().chain(bytes)) }

#[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
pub(crate) fn encoded(hash: Sha256) -> Digest { hex::encode(hash.finalize_fixed()).parse::<Sha256Digest>().expect("a SHA-256 digest").into() }
