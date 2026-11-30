use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{self, Path, PathBuf, StripPrefixError};

use zirbana_codegen::typescript::tsconfig::{Config, Extends};
use zirbana_codegen::{CodegenError, csharp, python, rust, typescript};
use zirbana_document::{App, Base, Document, Name, Source};
use zirbana_plan::folder::{EngineHome, Own};

use crate::error::EngineError;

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

pub(crate) fn kept(document: &Document, home: &Path) -> Result<Vec<PathBuf>, EngineError> {
    fn placed(app: &App) -> Result<Option<(PathBuf, String)>, EngineError> {
        fn tsconfig(folder: &Path, app: &Name) -> Result<PathBuf, EngineError> {
            fn followed(extends: &Extends, manifests: &mut BTreeMap<PathBuf, String>, seen: &mut BTreeSet<PathBuf>) -> io::Result<Option<(PathBuf, String)>> {
                let read = extends.manifests().filter(|manifest| !manifests.contains_key(manifest)).map(present).collect::<io::Result<Vec<_>>>()?;
                manifests.extend(read.into_iter().flatten());
                let candidates = extends.candidates(manifests).into_iter().take_while(|candidate| !seen.contains(candidate));
                let reached = candidates.map(present).find_map(Result::transpose).transpose()?;
                Ok(reached.filter(|(path, _)| seen.insert(path.clone())))
            }
            let refused = |source| EngineError::Placed { app: app.clone(), source };
            let within = path::absolute(folder)?;
            let names = fs_err::read_dir(&within)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
            let mut pending = Config::projects(&within, names).map(|at| fs_err::read_to_string(&at).map(|text| (at, text))).collect::<io::Result<Vec<_>>>()?;
            let mut seen = pending.iter().map(|(at, _)| at.clone()).collect::<BTreeSet<_>>();
            let (mut configs, mut manifests) = (BTreeMap::new(), BTreeMap::new());
            while let Some((at, text)) = pending.pop() {
                let config = Config::read(at.clone(), &text).map_err(refused)?;
                let reached = config.extended().map(|extends| followed(extends, &mut manifests, &mut seen)).collect::<io::Result<Vec<_>>>()?;
                pending.extend(reached.into_iter().flatten());
                configs.insert(at, config);
            }
            let file = typescript::tsconfig::path(&within, &configs, &manifests).map_err(refused)?;
            match file.strip_prefix(&within) {
                Ok(relative) => Ok(folder.join(relative)),
                Err(StripPrefixError { .. }) => Ok(file),
            }
        }
        fn pyproject(folder: &Path, app: &Name) -> Result<Option<PathBuf>, EngineError> {
            let Some((_, text)) = present(folder.join(python::app_file::CONFIG))? else { return Ok(None) };
            let packages = python::app_file::packages(folder, &text).map_err(|source| EngineError::Placed { app: app.clone(), source })?;
            let held = packages.markers().map(|marker| match fs_err::metadata(&marker) {
                Ok(metadata) => Ok(metadata.is_file().then_some(marker)),
                Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
                Err(unread) => Err(unread),
            });
            let held = held.filter_map(Result::transpose).collect::<io::Result<BTreeSet<_>>>()?;
            Ok(Some(packages.path(&held)))
        }
        let name = app.id.name();
        let unrooted = |source| EngineError::Module { app: name.clone(), source };
        let (file, text) = match &app.source {
            Source::Base(Base::Node(package)) if fs_err::exists(package.folder.as_path())? => (tsconfig(package.folder.as_path(), name)?, typescript::resources::written(app)),
            Source::Base(Base::Python(package)) if let Some(file) = pyproject(package.folder.as_path(), name)? => (file, python::app_file::written(app)),
            Source::Base(Base::Dotnet(dotnet))
                if let Some((file, namespace)) = csharp::placed(dotnet.project.as_path())
                    && fs_err::exists(dotnet.project.as_path())? =>
                (file, csharp::written(app, &namespace)),
            Source::Base(Base::Rust(source)) if let Some(file) = cargo::module(source.folder.as_path(), source.bin.as_deref()).map_err(unrooted)? => (file, rust::written(app)),
            Source::Base(Base::Node(_) | Base::Python(_) | Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => {
                tracing::debug!(app = %name, "the app takes no file: this directory holds no folder or project file of it, or its base or language has no writer");
                return Ok(None);
            }
        };
        let text = text.map_err(|fmt::Error| EngineError::Resources { app: name.clone(), source: CodegenError::Format { file: file.clone() } })?;
        Ok(Some((file, text)))
    }
    fn written(place: &Path, wanted: &[u8]) -> io::Result<()> {
        match fs_err::read(place) {
            Ok(held) if held == wanted => return Ok(()),
            Ok(_) => {}
            Err(absent) if absent.kind() == ErrorKind::NotFound => {}
            Err(unread) => return Err(unread),
        }
        let within = place.with_file_name("");
        fs_err::create_dir_all(&within)?;
        let mut staged = tempfile::Builder::new().permissions(Permissions::from_mode(0o666)).tempfile_in(&within)?;
        staged.write_all(wanted)?;
        staged.persist(place).map(drop).map_err(|kept| kept.error)
    }
    let placed = document.apps.iter().map(placed).collect::<Result<Vec<_>, _>>()?;
    let files = placed.into_iter().flatten().map(|(file, text)| {
        written(&file.with_file_name(IGNORE_FILE), IGNORE_TEXT)?;
        written(&file, text.as_bytes()).map(|()| file)
    });
    let files = files.collect::<io::Result<Vec<_>>>()?;
    if !files.is_empty() {
        let root = fs_err::canonicalize(".")?;
        written(&zirbana_plan::folder::kept(EngineHome::User(home), Own::Root { root: &root }), root.as_os_str().as_encoded_bytes())?;
    }
    Ok(files)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod cargo;
