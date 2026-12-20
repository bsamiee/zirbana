use std::path::{Path, PathBuf};

use zirbana_document::application::App;

use crate::error::CodegenError;
use crate::property::Access;
use crate::{csharp, python, rust, typescript};

pub mod project;

#[derive(Debug, Clone, Copy)]
pub enum Layout<'project> {
    TypeScript,
    Python,
    Rust,
    CSharp { namespace: &'project str },
}

pub fn render(app: &App, layout: Layout<'_>, destination: &Path) -> Result<(PathBuf, String), CodegenError> {
    let access = Access::from(app);
    match layout {
        Layout::TypeScript => typescript::written(app, access),
        Layout::Python => python::written(app, access),
        Layout::Rust => rust::written(app, access),
        Layout::CSharp { namespace } => csharp::written(app, access, namespace),
    }
    .map(|source| (destination.to_owned(), source))
    .map_err(|_| CodegenError::Format { file: destination.to_owned() })
}
