use core::{cmp::Ordering, iter};
use std::{collections::BTreeMap, io};

use bytes::Bytes;
use itertools::{Either, Itertools};
use oci_spec::image::{Descriptor, Digest, MediaType, Platform, SCHEMA_VERSION, Sha256Digest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use serde_path_to_error::Track;
use serde_with::skip_serializing_none;
use sha2::Sha256;
use sha2::digest::{FixedOutput, Update};

use crate::{errors::RegistryError, platforms};

// --- [VALUES] --------------------------------------------------------------------------

const RUST_FIELDS: [&str; 2] = ["os_version", "os_features"];
const OCI_FIELDS: [&str; 2] = ["os.version", "os.features"];

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub(crate) enum Contents {
    Index { manifests: Vec<Descriptor> },
    Image { config: Box<Descriptor>, layers: Vec<Descriptor> },
}

impl Contents {
    pub(crate) fn children(&self) -> &[Descriptor] {
        match self {
            Self::Index { manifests } => manifests,
            Self::Image { .. } => &[],
        }
    }

    pub(crate) fn blobs(&self) -> impl Iterator<Item = &Descriptor> {
        match self {
            Self::Index { .. } => Either::Left(iter::empty()),
            Self::Image { config, layers } => Either::Right(iter::once(&**config).chain(layers)),
        }
    }

    const fn media_type(&self) -> MediaType {
        match self {
            Self::Index { .. } => MediaType::ImageIndex,
            Self::Image { .. } => MediaType::ImageManifest,
        }
    }
}

#[skip_serializing_none]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Manifest {
    schema_version: u32,
    media_type: Option<MediaType>,
    pub(crate) artifact_type: Option<MediaType>,
    pub(crate) subject: Option<Descriptor>,
    annotations: Option<BTreeMap<String, String>>,
    #[serde(flatten)]
    pub(crate) contents: Contents,
}

impl Manifest {
    pub(crate) fn named(&self) -> impl Iterator<Item = &Digest> { self.contents.children().iter().chain(&self.subject).map(Descriptor::digest) }
    pub(crate) fn annotations(&self) -> BTreeMap<String, String> { self.annotations.clone().unwrap_or_default() }

    pub(crate) fn referring_to(self, subject: Descriptor) -> Self { Self { subject: Some(subject), ..self } }

    pub(crate) fn annotated(self, annotations: BTreeMap<String, String>) -> Self {
        let joined = self.annotations().into_iter().chain(annotations).collect::<BTreeMap<_, _>>();
        Self { annotations: Some(joined).filter(|joined| !joined.is_empty()), ..self }
    }
}

impl From<Contents> for Manifest {
    fn from(contents: Contents) -> Self { Self { schema_version: SCHEMA_VERSION, media_type: Some(contents.media_type()), artifact_type: None, subject: None, annotations: None, contents } }
}

#[derive(Debug, Clone)]
pub(crate) struct Document {
    pub(crate) digest: Digest,
    pub(crate) bytes: Bytes,
    pub(crate) manifest: Box<Manifest>,
}

impl Document {
    pub(crate) fn encode(manifest: Manifest) -> Result<Self, RegistryError> {
        let bytes = serde_json::to_value(&manifest).and_then(|document| serde_jcs::to_vec(&rename_platform_fields(document, RUST_FIELDS, OCI_FIELDS))).map_err(io::Error::from)?;
        Ok(Self { digest: sha256(&bytes), bytes: bytes.into(), manifest: Box::new(manifest) })
    }

    pub(crate) fn decode(digest: Digest, bytes: Bytes) -> Result<Self, RegistryError> {
        let manifest = decode_oci(digest.as_ref(), &bytes)?;
        Ok(Self { digest, bytes, manifest })
    }

    pub(crate) fn join<'part>(parts: impl IntoIterator<Item = (&'part Self, &'part [Variant])>, annotations: BTreeMap<String, String>) -> Result<Self, RegistryError> {
        let ordered = parts
            .into_iter()
            .sorted_by_cached_key(|&(document, variants)| (variants.first().map(|variant| platforms::display(&variant.platform).to_string()), document.digest.as_ref()))
            .collect::<Vec<_>>();
        let available = ordered.iter().flat_map(|(_, variants)| *variants).unique_by(|&variant| &variant.manifest);
        if let Some([first, _]) = available.array_combinations().find(|[first, second]| platforms::compare(&first.platform, &second.platform) == Some(Ordering::Equal)) {
            return Err(RegistryError::DuplicatePlatform { platform: Box::new(first.platform.clone()) });
        }
        let entries = ordered.into_iter().flat_map(|(document, variants)| match &document.manifest.contents {
            Contents::Index { manifests } => manifests.iter().filter(|entry| belongs(entry, variants)).cloned().collect(),
            Contents::Image { .. } => {
                let mut entry = document.descriptor();
                entry.set_platform(variants.first().map(|variant| variant.platform.clone()));
                vec![entry]
            }
        });
        let index = Manifest::from(Contents::Index { manifests: entries.unique_by(|entry| entry.digest().clone()).collect() });
        Self::encode(index.annotated(annotations))
    }

    pub(crate) fn image(&self) -> Result<(&Descriptor, &[Descriptor]), RegistryError> {
        match &self.manifest.contents {
            Contents::Image { config, layers } => Ok((&**config, layers.as_slice())),
            Contents::Index { .. } => Err(RegistryError::malformed(format!("image `{}`", self.digest), "it is an index, where a single image or artifact belongs")),
        }
    }

    pub(crate) fn media_type(&self) -> MediaType { self.manifest.media_type.clone().unwrap_or_else(|| self.manifest.contents.media_type()) }
    pub(crate) fn descriptor(&self) -> Descriptor { Descriptor::new(self.media_type(), self.bytes.len().try_into().unwrap_or(u64::MAX), self.digest.clone()) }

    pub(crate) fn referrer(&self) -> Result<Descriptor, RegistryError> {
        let ((config, _), Manifest { artifact_type, annotations, .. }) = (self.image()?, &*self.manifest);
        let mut entry = self.descriptor();
        entry.set_artifact_type(artifact_type.clone().or_else(|| Some(config.media_type().clone()))).set_annotations(annotations.clone().map(|annotations| annotations.into_iter().collect()));
        Ok(entry)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn sha256(bytes: &[u8]) -> Digest { encoded(Sha256::default().chain(bytes)) }

#[expect(clippy::expect_used, reason = "`hex::encode` of a SHA-256 writes the 64 lowercase hex digits a `Sha256Digest` holds")]
pub(crate) fn encoded(hash: Sha256) -> Digest { hex::encode(hash.finalize_fixed()).parse::<Sha256Digest>().expect("a SHA-256 digest").into() }

fn belongs(entry: &Descriptor, variants: &[Variant]) -> bool {
    let described = entry.annotations().as_ref().and_then(|annotations| annotations.get("vnd.docker.reference.digest")).map(String::as_str);
    let own = || entry.platform().as_ref().filter(|platform| platforms::is_known(platform)).map(|_| entry.digest().as_ref());
    described.or_else(own).is_none_or(|image: &str| variants.iter().any(|variant| variant.manifest.as_ref() == image))
}

pub(crate) fn decode<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let whole = serde_path_to_error::deserialize(&mut json).and_then(|value| json.end().map(|()| value).map_err(|source| serde_path_to_error::Error::new(Track::new().path(), source)));
    whole.map_err(|source| RegistryError::malformed(format!("the JSON of `{subject}`"), source))
}

pub(crate) fn decode_oci<T: DeserializeOwned>(subject: &str, bytes: &[u8]) -> Result<T, RegistryError> {
    let document = rename_platform_fields(decode(subject, bytes)?, OCI_FIELDS, RUST_FIELDS);
    serde_path_to_error::deserialize(document).map_err(|source| RegistryError::malformed(format!("the JSON of `{subject}`"), source))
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
