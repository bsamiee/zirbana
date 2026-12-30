use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use zirbana_registry::PinnedImage;

use crate::ecosystems::Application;
use crate::variables::VariableName;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub content: Content,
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
}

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
    pub contexts: BTreeMap<String, BuildContext> = BTreeMap::new(),
    pub target: Option<String> = None,
    pub arguments: BTreeMap<VariableName, String> = BTreeMap::new(),
    pub secrets: BTreeSet<VariableName> = BTreeSet::new(),
    pub develop: Option<DevelopmentStage> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildContext {
    App { content: Box<Content>, generated: BTreeMap<String, String> },
    Folder(PathBuf),
    Image(PinnedImage),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DevelopmentStage {
    pub target: Option<String> = None,
    pub sync: BTreeMap<PathBuf, String> = BTreeMap::new(),
}
