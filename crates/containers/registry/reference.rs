use core::{fmt, str::FromStr};

use oci_spec::distribution::Reference;
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use serde_with::{As, DisplayFromStr};

use crate::credentials::{Credential, Host};
use crate::errors::{RegistryError, digest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub struct PinnedImage {
    #[serde(with = "As::<DisplayFromStr>")]
    pub reference: Reference,
    pub digest: Digest,
    #[serde(with = "As::<Option<Credential>>")]
    pub credential: Option<Credential>,
}

impl PinnedImage {
    #[must_use]
    pub fn new(reference: &Reference, digest: Digest, credential: Option<Credential>) -> Self {
        let pinned = match reference.tag() {
            Some(tag) => Reference::with_tag_and_digest(reference.registry().to_owned(), reference.repository().to_owned(), tag.to_owned(), digest.to_string()),
            None => reference.clone_with_digest(digest.to_string()),
        };
        Self { reference: pinned, digest, credential }
    }

    #[must_use]
    pub fn with_digest(&self, digest: Digest) -> Self { Self { reference: self.reference.clone_with_digest(digest.to_string()), digest, credential: self.credential.clone() } }

    #[must_use]
    pub fn mirror(&self) -> Option<Reference> {
        let has_mirror = Host::from(&self.reference) == Host::DOCKER_HUB;
        has_mirror.then(|| Reference::with_digest("mirror.gcr.io".to_owned(), self.reference.repository().to_owned(), self.digest.to_string()))
    }
}

impl FromStr for PinnedImage {
    type Err = RegistryError;

    fn from_str(image: &str) -> Result<Self, RegistryError> {
        let reference = image.parse::<Reference>().map_err(|source| RegistryError::Reference { image: image.to_owned(), source })?;
        Ok(Self::new(&reference, digest(image, reference.digest().unwrap_or_default())?, None))
    }
}

impl fmt::Display for PinnedImage {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.reference)?;
        self.credential.iter().try_for_each(|_| write!(out, " with the credential of {}", Host::from(&self.reference)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn tagged(repository: &Reference, tag: &str) -> Reference { Reference::with_tag(repository.registry().to_owned(), repository.repository().to_owned(), tag.to_owned()) }
