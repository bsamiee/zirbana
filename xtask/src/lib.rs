//! Codegen and checks that need the Rust types: the interface description, the source generated from it, and the version each package states.

use core::{fmt, iter};
use std::io;
use std::path::{Path, PathBuf};

use nonempty_collections::NEVec;
use serde::Deserialize;
use zirbana_codegen::CodegenError;
use zirbana_types::Document;

/// Release of the workspace, the one version every package states.
const WORKSPACE: &str = env!("CARGO_PKG_VERSION");

/// Writes and checks what the Rust types state: `zirbana.schema.json`, the generated builders, and each package's version.
#[derive(Debug, Clone, Copy, clap::Parser)]
#[command(about)]
pub enum Command {
    /// Writes `zirbana.schema.json` and the source generated from it
    Write,
    /// Fails when a written file is stale or a package's version differs from the workspace's
    Check,
}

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
    #[error("stale, run `cargo xtask write`:{}", fmt::from_fn(|out| paths.iter().try_for_each(|path| write!(out, " `{}`", path.display()))))]
    Stale { paths: NEVec<PathBuf> },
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

/// Runs `command` over the repository at `root`, against each file the Rust types state there.
pub fn run(command: Command, root: &Path) -> Result<(), XtaskError> {
    type Generator = fn(&serde_json::Value) -> Result<Vec<(PathBuf, String)>, CodegenError>;
    let (description, typescript) = (schemars::schema_for!(Document), Path::new("packages/javascript/zirbana"));
    let packages: [(&Path, Generator); 2] = [(typescript, zirbana_codegen::typescript::builders::modules), (Path::new("packages/python/zirbana"), zirbana_codegen::python::builders::modules)];
    let generated = packages
        .into_iter()
        .map(|(package, generator)| generator(description.as_value()).map(|modules| modules.into_iter().map(|(path, text)| (package.join(path), text))))
        .collect::<Result<Vec<_>, _>>()?;
    let mut wanted = iter::once((PathBuf::from("zirbana.schema.json"), format!("{:#}\n", description.as_value()))).chain(generated.into_iter().flatten());
    match command {
        Command::Write => wanted.try_for_each(|(path, text)| {
            let path = root.join(path);
            path.parent().map_or(Ok(()), fs_err::create_dir_all).and_then(|()| fs_err::write(path, text)).map_err(XtaskError::from)
        }),
        Command::Check => {
            let manifest = typescript.join("package.json");
            let Manifest { version } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&fs_err::read_to_string(root.join(&manifest))?))
                .map_err(|source| XtaskError::Manifest { path: manifest.clone(), source })?;
            (version == WORKSPACE).ok_or(XtaskError::Version { path: manifest, found: version })?;
            let stale = wanted
                .filter_map(|(path, text)| match fs_err::read_to_string(root.join(&path)) {
                    Ok(found) => (found != text).then_some(Ok(path)),
                    Err(source) if source.kind() == io::ErrorKind::NotFound => Some(Ok(path)),
                    Err(source) => Some(Err(source)),
                })
                .collect::<io::Result<Vec<_>>>()?;
            NEVec::try_from_vec(stale).map_or(Ok(()), |paths| Err(XtaskError::Stale { paths }))
        }
    }
}
