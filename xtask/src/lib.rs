//! Codegen and checks that need the Rust types: the interface description, the source generated from it, and the version each package states.

use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use zirbana_catalog as _;
use zirbana_codegen::CodegenError;
use zirbana_providers as _;
use zirbana_types::Document;

/// Release of the workspace, the one version every package states.
const WORKSPACE: &str = env!("CARGO_PKG_VERSION");
/// Folder of the TypeScript declaring package, from the repository root.
const TYPESCRIPT: &str = "packages/javascript/zirbana";

/// Each way a task of `xtask` fails.
#[derive(Debug, thiserror::Error)]
pub enum XtaskError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Codegen(#[from] CodegenError),
    #[error("`{path}` is not a manifest with a version", path = path.display())]
    Manifest { path: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{path}` states version `{found}`, where the workspace states `{WORKSPACE}`", path = path.display())]
    Version { path: PathBuf, found: String },
    #[error("stale, run `cargo xtask write`: {}", paths.iter().map(|path| format!("`{}`", path.display())).collect::<Vec<_>>().join(", "))]
    Stale { paths: Vec<PathBuf> },
}

impl From<XtaskError> for sysexits::ExitCode {
    fn from(value: XtaskError) -> Self {
        match value {
            XtaskError::Io(source) => source.into(),
            XtaskError::Codegen(_) => Self::Software,
            XtaskError::Manifest { path: _, source: _ } | XtaskError::Version { path: _, found: _ } | XtaskError::Stale { paths: _ } => Self::DataErr,
        }
    }
}

/// The part of a package manifest this task reads.
#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
}

/// Each file the Rust types state, by its path from the repository root, with the text it must hold.
fn wanted() -> Result<[(PathBuf, String); 2], CodegenError> {
    let description = schemars::schema_for!(Document);
    let (builders, source) = zirbana_codegen::typescript::builders::source(description.as_value())?;
    Ok([(PathBuf::from("zirbana.schema.json"), format!("{:#}\n", description.as_value())), (Path::new(TYPESCRIPT).join(builders), source)])
}

/// Writes each file the Rust types state under `root`.
pub fn write(root: &Path) -> Result<(), XtaskError> {
    wanted()?.into_iter().try_for_each(|(path, text)| {
        let path = root.join(path);
        path.parent().map_or(Ok(()), fs_err::create_dir_all).and_then(|()| fs_err::write(path, text)).map_err(XtaskError::from)
    })
}

/// Fails when a package under `root` states a version other than the workspace's, or a file the Rust types state differs from what `write` writes.
pub fn check(root: &Path) -> Result<(), XtaskError> {
    let manifest = Path::new(TYPESCRIPT).join("package.json");
    let Manifest { version } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&fs_err::read_to_string(root.join(&manifest))?))
        .map_err(|source| XtaskError::Manifest { path: manifest.clone(), source })?;
    (version == WORKSPACE).then_some(()).ok_or(XtaskError::Version { path: manifest, found: version })?;
    let stale = wanted()?
        .into_iter()
        .filter_map(|(path, text)| match fs_err::read_to_string(root.join(&path)) {
            Ok(found) => (found != text).then_some(Ok(path)),
            Err(source) if source.kind() == io::ErrorKind::NotFound => Some(Ok(path)),
            Err(source) => Some(Err(source)),
        })
        .collect::<io::Result<Vec<_>>>()?;
    stale.is_empty().then_some(()).ok_or(XtaskError::Stale { paths: stale })
}
