use core::iter;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use zirbana::{app::App, project::Document, reference::ProcessReference};

use crate::access::{Access, Library};
use crate::descriptions::Interface;
use crate::errors::RenderError;
use crate::queries::Query;
use crate::writer::{Content, Writer};
use crate::{csharp::CSharp, python::Python, rust::Rust, typescript::JavaScript, typescript::TypeScript};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    TypeScript,
    JavaScript,
    Python,
    Rust,
    CSharp,
}

impl Language {
    const fn writer(self) -> &'static dyn Writer {
        match self {
            Self::TypeScript => &TypeScript,
            Self::JavaScript => &JavaScript,
            Self::Python => &Python,
            Self::Rust => &Rust,
            Self::CSharp => &CSharp,
        }
    }

    pub fn library(self) -> String { self.writer().library() }

    pub fn client_types(self) -> Option<String> { self.writer().client_types() }
}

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
    pub(crate) fn within(parent: &Path, language: Language, library: Library) -> Self {
        let layout = language.writer().layout();
        Self { path: parent.join(layout.folder).join(layout.reader), language, library, .. }
    }

    pub fn render(&self, document: &Document, app: &App, inputs: Inputs<'_>) -> Result<Vec<(PathBuf, String)>, NEVec<RenderError>> {
        let writer = self.language.writer();
        let layout = writer.layout();
        let access = &Access::new(document, app, inputs, self.library, layout.copies_fixtures, &self.features);
        let beside = layout.beside.iter().filter(|(content, _)| content.is_written(access)).map(|&(content, file)| (content, self.path.with_file_name(file)));
        let contents = iter::chain([(Content::Reader, self.path.clone())], beside);
        contents.map(|(content, path)| writer.write(content, path, access)).collect::<Result<Vec<_>, _>>().map(|files| files.concat())
    }
}
