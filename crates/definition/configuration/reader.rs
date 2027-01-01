use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use zirbana::{app::App, project::Document, reference::ProcessReference};

use crate::access::{Access, Library};
use crate::descriptions::Interface;
use crate::errors::RenderError;
use crate::queries::Query;
use crate::{csharp, python, rust, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) type Files = Result<Vec<(PathBuf, String)>, NEVec<RenderError>>;

// --- [LANGUAGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    TypeScript,
    JavaScript,
    Python,
    Rust,
    CSharp,
}

impl Language {
    pub fn library(self) -> Vec<(&'static str, String)> { (self.layout().sources)() }

    pub(crate) const fn layout(self) -> &'static Layout {
        match self {
            Self::TypeScript | Self::JavaScript => &typescript::LAYOUT,
            Self::Python => &python::LAYOUT,
            Self::Rust => &rust::LAYOUT,
            Self::CSharp => &csharp::LAYOUT,
        }
    }
}

pub(crate) struct Layout {
    pub(crate) folder: &'static str,
    pub(crate) reader: &'static str,
    pub(crate) library: &'static str,
    pub(crate) copies_fixtures: bool,
    pub(crate) sources: fn() -> Vec<(&'static str, String)>,
    pub(crate) render: fn(&Path, &Access<'_>) -> Files,
}

// --- [READERS]

#[derive(Debug, Clone, Copy)]
pub struct Inputs<'read> {
    pub queries: &'read [Query<'read>] = &[],
    pub interfaces: &'read [(ProcessReference, Interface)] = &[],
    pub stubs: &'read [(ProcessReference, Vec<(PathBuf, String)>)] = &[],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reader {
    pub path: PathBuf,
    pub language: Language,
    pub library: Library = Library::Embedded,
    pub features: BTreeSet<String> = BTreeSet::new(),
    pub incomplete_config: Option<PathBuf> = None,
}

impl Reader {
    pub(crate) fn within(parent: &Path, language: Language, features: impl IntoIterator<Item = String>) -> Self {
        let (layout, features) = (language.layout(), features.into_iter().collect::<BTreeSet<_>>());
        let library = if features.contains(layout.library) { Library::Referenced } else { Library::Embedded };
        Self { path: parent.join(layout.folder).join(layout.reader), language, library, features, .. }
    }

    pub fn render(&self, document: &Document, app: &App, inputs: Inputs<'_>) -> Result<Vec<(PathBuf, String)>, NEVec<RenderError>> {
        (self.language.layout().render)(&self.path, &Access::new(document, app, inputs, self))
    }
}
