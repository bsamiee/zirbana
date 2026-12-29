// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dockerfile;

use core::cmp::Ordering;
use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use gix::ObjectId;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::{canonical_digest, platforms, tagged};

use crate::ecosystems::{Application, VariableName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Application(Application),
    Dockerfile(Dockerfile),
    Files { folder: PathBuf, from: Option<Application> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dockerfile {
    pub path: PathBuf,
    pub context: Option<PathBuf> = None,
    pub target: Option<String> = None,
    pub arguments: BTreeMap<VariableName, String> = BTreeMap::new(),
    pub secrets: BTreeSet<VariableName> = BTreeSet::new(),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct DockerfileFrontend {
    pub filename: String,
    pub context: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub content: Content,
    pub platforms: NEVec<Platform>,
    pub generated: BTreeMap<String, String> = BTreeMap::new(),
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct ImageDefinition {
    #[serde_as(as = "DisplayFromStr")]
    pub tree: ObjectId,
    pub dockerfile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontend: Option<DockerfileFrontend> = None,
    pub arguments: BTreeMap<VariableName, String>,
    pub secrets: BTreeSet<VariableName>,
    pub labels: BTreeMap<String, String>,
    pub cross: bool,
    pub platforms: NEVec<Platform>,
}

impl ImageDefinition {
    #[must_use]
    pub fn digest(&self) -> Digest { identity(self) }

    pub(crate) fn normalized(mut self) -> Self {
        self.platforms
            .iter_mut()
            .filter(|platform| platform.variant().is_some())
            .filter(|platform| platforms::compare(&platforms::new(platform.os().clone(), platform.architecture().clone(), None), platform) == Some(Ordering::Equal))
            .for_each(|platform| {
                platform.set_variant(None);
            });
        self.platforms.sort_by(|left, right| {
            platforms::display(left)
                .to_string()
                .cmp(&platforms::display(right).to_string())
                .then_with(|| left.os_version().cmp(right.os_version()))
                .then_with(|| left.os_features().cmp(right.os_features()))
                .then_with(|| left.features().cmp(right.features()))
        });
        self.platforms.dedup();
        self
    }

    pub(crate) fn each(&self) -> impl Iterator<Item = Self> { self.platforms.iter().map(|platform| Self { platforms: NEVec::new(platform.clone()), ..self.clone() }) }

    #[must_use]
    pub fn published_in(&self, repository: &Reference) -> Reference { tagged(repository, self.digest().digest()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Definitions, scopes and evaluations hold text, lists and maps of text, flags and platforms alone")]
pub(crate) fn identity(value: &impl Serialize) -> Digest { canonical_digest(value).expect("canonical JSON of text") }

pub(crate) fn tag_with_suffix(reference: &Reference, suffix: impl Display) -> Reference { tagged(reference, &format!("{}-{suffix}", reference.tag().unwrap_or("cache")).replace(['/', ','], "-")) }
