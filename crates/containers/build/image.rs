// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dockerfile;
pub(crate) mod recipe;

use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gix::ObjectId;
use gix::hash::Kind;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use zirbana_registry::{platforms, sha256, tagged};

use crate::ecosystems::{Application, EcosystemError, VariableName, join_within};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Application(Application),
    Dockerfile(Dockerfile),
    Files { folder: PathBuf, from: Option<Application> },
}

impl Content {
    fn values(&self) -> (BTreeMap<VariableName, String>, BTreeSet<VariableName>) {
        match self {
            Self::Application(Application { arguments, secrets, .. })
            | Self::Files { from: Some(Application { arguments, secrets, .. }), .. }
            | Self::Dockerfile(Dockerfile { arguments, secrets, .. }) => (arguments.clone(), secrets.clone()),
            Self::Files { from: None, .. } => <_>::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dockerfile {
    pub path: PathBuf,
    pub context: Option<PathBuf> = None,
    pub target: Option<String> = None,
    pub arguments: BTreeMap<VariableName, String> = BTreeMap::new(),
    pub secrets: BTreeSet<VariableName> = BTreeSet::new(),
    pub develop: Option<DevelopmentStage> = None,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DevelopmentStage {
    pub target: Option<String> = None,
    pub sync: BTreeMap<PathBuf, String> = BTreeMap::new(),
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

impl Image {
    #[must_use]
    pub const fn reloads(&self) -> bool {
        match &self.content {
            Content::Application(_) => true,
            Content::Dockerfile(Dockerfile { develop, .. }) => develop.is_some(),
            Content::Files { .. } => false,
        }
    }

    pub(crate) fn definition(&self) -> Result<ImageDefinition, EcosystemError> {
        let (arguments, secrets) = self.content.values();
        secrets.iter().find(|name| arguments.contains_key(*name)).map_or(Ok(()), |name| Err(EcosystemError::PublicSecret { name: name.clone() }))?;
        let (tree, platforms) = (ObjectId::null(Kind::default()), self.platforms.clone());
        Ok(ImageDefinition { tree, dockerfile: String::new(), arguments, secrets, labels: self.labels.clone(), cross: false, platforms, .. })
    }

    pub(crate) fn generated_files(&self) -> Result<BTreeMap<String, Vec<u8>>, EcosystemError> {
        self.generated.iter().map(|(path, text)| Ok((join_within("", Path::new(path))?, text.as_bytes().to_vec()))).collect()
    }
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

    pub(crate) fn normalized(self) -> Self {
        let mut platforms = self.platforms.into_nonempty_iter().map(platforms::normalized).collect::<NEVec<_>>();
        platforms.sort_by_key(|platform| (platforms::display(platform).to_string(), platform.os_version().clone(), platform.os_features().clone(), platform.features().clone()));
        platforms.dedup();
        Self { platforms, ..self }
    }

    pub(crate) fn each(&self) -> impl Iterator<Item = Self> { self.platforms.iter().map(|platform| Self { platforms: NEVec::new(platform.clone()), ..self.clone() }) }

    #[must_use]
    pub fn published_in(&self, repository: &Reference) -> Reference { tagged(repository, self.digest().digest()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "Definitions, scopes and evaluations hold text, lists and maps of text, flags and platforms alone")]
pub(crate) fn identity(value: &impl Serialize) -> Digest { sha256(&serde_jcs::to_vec(value).expect("canonical JSON of text")) }

pub(crate) fn tag_with_suffix(reference: &Reference, suffix: impl Display) -> Reference { tagged(reference, &format!("{}-{suffix}", reference.tag().unwrap_or("cache")).replace(['/', ','], "-")) }
