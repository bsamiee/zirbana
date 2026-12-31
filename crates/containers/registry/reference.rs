use core::{fmt, str::FromStr};

use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Sha256Digest};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, DisplayFromStr};

use crate::errors::RegistryError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PinnedImage {
    pub mut(self) reference: Reference,
    pub mut(self) digest: Digest,
}

impl PinnedImage {
    pub fn new(reference: &Reference, digest: Digest) -> Self {
        let pinned = match reference.tag() {
            Some(tag) => Reference::with_tag_and_digest(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned(), digest.to_string()),
            None => reference.clone_with_digest(digest.to_string()),
        };
        Self { reference: pinned, digest }
    }

    pub fn with_digest(&self, digest: Digest) -> Self { Self { reference: self.reference.clone_with_digest(digest.to_string()), digest } }
}

impl FromStr for PinnedImage {
    type Err = RegistryError;

    fn from_str(image: &str) -> Result<Self, RegistryError> { Self::try_from(&image.parse::<Reference>().map_err(|source| RegistryError::Reference { image: image.to_owned(), source })?) }
}

impl TryFrom<&Reference> for PinnedImage {
    type Error = RegistryError;

    fn try_from(reference: &Reference) -> Result<Self, RegistryError> { Ok(Self::new(reference, digest(&reference.whole(), reference.digest().unwrap_or_default())?)) }
}

impl fmt::Display for PinnedImage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.reference.fmt(out) }
}

impl Serialize for PinnedImage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(self) }
}

impl<'de> Deserialize<'de> for PinnedImage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { DisplayFromStr::deserialize_as(deserializer) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn tagged(repository: &Reference, tag: &str) -> Reference { Reference::with_tag(repository.registry().to_owned(), repository.repository().to_owned(), tag.to_owned()) }

pub(crate) fn digest(subject: &str, text: &str) -> Result<Digest, RegistryError> {
    let parsed = text.strip_prefix("sha256:").unwrap_or(text).parse::<Sha256Digest>();
    parsed.map(Digest::from).map_err(|source| RegistryError::malformed(format!("digest `{text}` of `{subject}`"), source))
}

pub(crate) fn referrers_tag(subject: &Digest) -> String {
    const LONGEST_DIGEST: usize = 64;
    format!("{}-{}", subject.algorithm(), subject.digest().get(..LONGEST_DIGEST).unwrap_or_else(|| subject.digest()))
}

pub(crate) fn attachment_tags(subject: &Digest) -> [String; 3] { ["sig", "att", "sbom"].map(|kind| format!("{}.{kind}", referrers_tag(subject))) }
