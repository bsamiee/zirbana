use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use atomic_write_file::{AtomicWriteFile, unix};
use zirbana_codegen::application::{Layout, project, render};
use zirbana_document::application::App;
use zirbana_document::application::source::Base;
use zirbana_plan::folder::{EngineHome, Own};

use crate::error::DeploymentError;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const IGNORE_FILE: &str = ".gitignore";

pub(crate) const IGNORE_TEXT: &[u8] = b"*\n";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn present(at: PathBuf) -> io::Result<Option<(PathBuf, String)>> {
    match fs_err::read_to_string(&at) {
        Ok(text) => Ok(Some((at, text))),
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::IsADirectory) => Ok(None),
        Err(unread) => Err(unread),
    }
}

pub(crate) fn generated(app: &App, root: &Path) -> Result<Option<(PathBuf, String)>, DeploymentError> {
    let name = app.id.name();
    let unrooted = |source| DeploymentError::Module { app: name.clone(), source };
    let refused = |source| DeploymentError::Resources { app: name.clone(), source };
    let generated = match app.source.base() {
        Some(Base::Node(package)) => {
            let folder = root.join(package.folder.as_path());
            fs_err::exists(&folder)?.then(|| project::typescript(&folder, root).map(|file| (file, Layout::TypeScript)).map_err(refused)).transpose()?
        }
        Some(Base::Python(package)) => layout::pyproject(&root.join(package.folder.as_path()), name)?.map(|file| (file, Layout::Python)),
        Some(Base::Dotnet(dotnet)) => return layout::dotnet(&root.join(dotnet.project.as_path()), name)?
            .map(|(file, namespace)| render(app, Layout::CSharp { namespace: &namespace }, &file).map_err(refused)).transpose(),
        Some(Base::Rust(source)) => cargo::module(&root.join(source.folder.as_path()), source.bin.as_deref()).map_err(unrooted)?.map(|file| (file, Layout::Rust)),
        None => {
            tracing::debug!(app = %name, "the app takes no file: this directory holds no folder or project file of it, or its base or language has no writer");
            None
        }
    };
    generated.map(|(file, layout)| render(app, layout, &file).map_err(refused)).transpose()
}

pub fn generate<'app>(apps: impl IntoIterator<Item = &'app App>, home: &Path, root: &Path) -> Result<Vec<PathBuf>, DeploymentError> {
    fn identity(path: &Path) -> io::Result<PathBuf> {
        path.ancestors()
            .map(|parent| match fs_err::canonicalize(parent) {
                Ok(actual) => Ok(Some(actual.join(path.strip_prefix(parent).map_err(io::Error::other)?))),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            })
            .find_map(Result::transpose)
            .transpose()?
            .ok_or_else(|| ErrorKind::NotFound.into())
    }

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
    let root = fs_err::canonicalize(root)?;
    let outputs = apps.into_iter().map(|app| generated(app, &root).map(|generated| generated.map(|output| (app.id.name(), output)))).collect::<Result<Vec<_>, _>>()?;
    let mut owners = BTreeMap::new();
    let files = outputs
        .into_iter()
        .flatten()
        .map(|(app, (file, text))| {
            let ignored = file.with_file_name(IGNORE_FILE);
            let target = identity(&file)?;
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
    (!files.is_empty()).then(|| written(&zirbana_plan::folder::kept(EngineHome::User(home), Own::Root { root: &root }), root.as_os_str().as_encoded_bytes())).transpose()?;
    Ok(files)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod cargo;
mod layout;
