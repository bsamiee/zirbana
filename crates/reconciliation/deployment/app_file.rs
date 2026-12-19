use core::fmt;
use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use atomic_write_file::{AtomicWriteFile, unix};
use zirbana_codegen::{CodegenError, csharp, python, rust, typescript};
use zirbana_document::{App, Base, Files, Source};
use zirbana_plan::{EngineHome, Own};

use crate::DeploymentError;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const IGNORE_FILE: &str = ".gitignore";

pub(crate) const IGNORE_TEXT: &[u8] = b"*\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn present(at: PathBuf) -> io::Result<Option<(PathBuf, String)>> {
    match fs_err::read_to_string(&at) {
        Ok(text) => Ok(Some((at, text))),
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(unread) => Err(unread),
    }
}

pub(crate) fn generated(app: &App) -> Result<Option<(PathBuf, String)>, DeploymentError> {
    let name = app.id.name();
    let unrooted = |source| DeploymentError::Module { app: name.clone(), source };
    let generated = match &app.source {
        Source::Base(Base::Node(package)) | Source::Files(Files { from: Some(Base::Node(package)), .. }) if fs_err::exists(package.folder.as_path())? =>
            Some((placement::node(package.folder.as_path(), name)?, typescript::written(app))),
        Source::Base(Base::Python(package)) if let Some(file) = placement::pyproject(package.folder.as_path(), name)? => Some((file, python::written(app))),
        Source::Base(Base::Dotnet(dotnet))
            if let Some((file, namespace)) = csharp::placed(dotnet.project.as_path())
                && fs_err::exists(dotnet.project.as_path())? =>
            Some((file, csharp::written(app, &namespace))),
        Source::Base(Base::Rust(source)) if let Some(file) = cargo::module(source.folder.as_path(), source.bin.as_deref()).map_err(unrooted)? => Some((file, rust::written(app))),
        Source::Base(Base::Node(_) | Base::Python(_) | Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => {
            tracing::debug!(app = %name, "the app takes no file: this directory holds no folder or project file of it, or its base or language has no writer");
            None
        }
    };
    generated
        .map(|(file, text)| {
            let text = text.map_err(|fmt::Error| DeploymentError::Resources { app: name.clone(), source: CodegenError::Format { file: file.clone() } })?;
            Ok((file, text))
        })
        .transpose()
}

pub fn generate<'app>(apps: impl IntoIterator<Item = &'app App>, home: &Path) -> Result<Vec<PathBuf>, DeploymentError> {
    fn written(place: &Path, wanted: &[u8]) -> io::Result<()> {
        let held = match fs_err::read(place) {
            Err(absent) if absent.kind() == ErrorKind::NotFound => None,
            read => Some(read?),
        };
        if held.as_deref() == Some(wanted) {
            Ok(())
        } else {
            fs_err::create_dir_all(place.with_file_name(""))?;
            let mut staged = unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(0o666).open(place)?;
            staged.write_all(wanted)?;
            staged.commit()
        }
    }
    let outputs = apps.into_iter().map(|app| generated(app).map(|generated| generated.map(|output| (app.id.name(), output)))).collect::<Result<Vec<_>, _>>()?;
    let mut owners = BTreeMap::new();
    let files = outputs
        .into_iter()
        .flatten()
        .map(|(app, (file, text))| {
            let ignored = file.with_file_name(IGNORE_FILE);
            let target = std::path::absolute(&file)?;
            if let Some(other) = owners.insert(target, app) {
                return Err(io::Error::new(ErrorKind::AlreadyExists, format!("apps `{other}` and `{app}` both write {}", file.display())));
            }
            let owned = match fs_err::read(&ignored) {
                Ok(content) => content == IGNORE_TEXT,
                Err(error) if error.kind() == ErrorKind::NotFound => !fs_err::exists(&file)?,
                Err(error) => return Err(error),
            };
            owned.then(|| (file, text, ignored.clone())).ok_or_else(|| io::Error::new(ErrorKind::AlreadyExists, format!("app `{app}` needs its own directory at {}", ignored.display())))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let files = files.into_iter().map(|(file, text, ignored)| {
        written(&ignored, IGNORE_TEXT)?;
        written(&file, text.as_bytes()).map(|()| file)
    });
    let files = files.collect::<io::Result<Vec<_>>>()?;
    (!files.is_empty())
        .then(|| {
            let root = fs_err::canonicalize(".")?;
            written(&zirbana_plan::kept(EngineHome::User(home), Own::Root { root: &root }), root.as_os_str().as_encoded_bytes())
        })
        .transpose()?;
    Ok(files)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod cargo;
mod placement;
