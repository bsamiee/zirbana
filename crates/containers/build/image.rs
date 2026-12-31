use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zirbana_registry::PinnedImage;

use crate::ecosystems::{Application, EcosystemError, join_within};
use crate::variables::{Variable, VariableName};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub content: Content,
    pub generated: BTreeMap<String, String> = BTreeMap::new(),
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
}

impl Image {
    pub const fn reloads(&self) -> bool {
        match &self.content {
            Content::Application(application) => application.static_files.is_none(),
            Content::Dockerfile(Dockerfile { develop, .. }) => develop.is_some(),
            Content::Files(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Application(Application),
    Dockerfile(Dockerfile),
    Files(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dockerfile {
    pub path: PathBuf,
    pub context: Option<PathBuf> = None,
    pub contexts: BTreeMap<String, BuildContext> = BTreeMap::new(),
    pub target: Option<String> = None,
    pub variables: BTreeMap<VariableName, Variable> = BTreeMap::new(),
    pub develop: Option<DevelopmentStage> = None,
}

impl Dockerfile {
    pub(crate) fn folder(&self) -> Result<PathBuf, EcosystemError> {
        let stated = self.context.as_deref().or_else(|| self.path.parent());
        join_within("", stated.unwrap_or_else(|| Path::new(""))).map(PathBuf::from)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildContext {
    App(Box<Image>),
    Folder(PathBuf),
    Image(PinnedImage),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DevelopmentStage {
    pub target: Option<String> = None,
    pub sync: BTreeMap<PathBuf, String> = BTreeMap::new(),
}
