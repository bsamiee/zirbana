use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::Permissions;
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{self, Path, PathBuf, StripPrefixError};

use serde::Deserialize;
use serde_json::Value;
use zirbana_catalog::Base;
use zirbana_codegen::typescript::resources::Config;
use zirbana_codegen::{App, CodegenError, ConfigError, Need, Setting, Unplaced, csharp, python, rust, typescript};
use zirbana_document::{Document, DocumentError, Source, fixture, given, variable};
use zirbana_planner::folder::Own;
use zirbana_types::{Key, Name, Scope};

use crate::error::EngineError;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Written {
    #[serde(default)]
    apps: Vec<Requests>,
}

#[derive(Deserialize)]
struct Requests {
    #[serde(default)]
    needs: BTreeMap<Key, Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn kept(document: &Document, bytes: &[u8], home: &Path) -> Result<Vec<PathBuf>, EngineError> {
    fn record(app: &zirbana_document::App, forms: BTreeMap<Key, Value>) -> App {
        let needs = iter::zip(given(app), forms.into_values())
            .map(|((key, category, member, variables), form)| (key.clone(), Need { category, member, request: fixture(app, key, form), variable: variable(key), variables }));
        let settings = app.settings.iter().map(|(key, setting)| {
            let secret = match setting {
                zirbana_document::Setting::Plain(_) => false,
                zirbana_document::Setting::Secret => true,
            };
            (key.clone(), Setting { variable: variable(key), secret })
        });
        App { name: app.id.name.clone(), needs: needs.collect(), settings: settings.collect() }
    }
    fn placed(app: &zirbana_document::App, record: &App) -> Result<Option<(PathBuf, String)>, EngineError> {
        fn tsconfig(folder: &Path, app: &Name) -> Result<PathBuf, EngineError> {
            fn extended(candidates: &[PathBuf], seen: &BTreeSet<PathBuf>) -> io::Result<Option<(PathBuf, String)>> {
                let read = candidates.iter().take_while(|at| !seen.contains(*at)).map(|at| match fs_err::read_to_string(at) {
                    Ok(text) => Some(Ok((at.clone(), text))),
                    Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => None,
                    Err(unread) => Some(Err(unread)),
                });
                read.flatten().next().transpose()
            }
            let refused = |source| EngineError::Placed { app: app.clone(), source };
            let within = path::absolute(folder)?;
            let names = fs_err::read_dir(&within)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
            let mut pending = Config::projects(&within, names).map(|at| fs_err::read_to_string(&at).map(|text| (at, text))).collect::<io::Result<Vec<_>>>()?;
            let mut seen = pending.iter().map(|(at, _)| at.clone()).collect::<BTreeSet<_>>();
            let mut configs = BTreeMap::new();
            while let Some((at, text)) = pending.pop() {
                let config = Config::read(at.clone(), &text).map_err(refused)?;
                let reached = config.extended().map(|candidates| extended(candidates, &seen)).collect::<io::Result<Vec<_>>>()?;
                let reached = reached.into_iter().flatten().filter(|(path, _)| seen.insert(path.clone())).collect::<Vec<_>>();
                pending.extend(reached);
                configs.insert(at, config);
            }
            let file = typescript::resources::path(&within, &configs).map_err(refused)?;
            match file.strip_prefix(&within) {
                Ok(relative) => Ok(folder.join(relative)),
                Err(StripPrefixError { .. }) => Ok(file),
            }
        }
        fn pyproject(folder: &Path, app: &Name) -> Result<PathBuf, EngineError> {
            let (config, refused) = (folder.join(python::resources::CONFIG), |source| EngineError::Placed { app: app.clone(), source });
            let text = match fs_err::read_to_string(&config) {
                Ok(text) => text,
                Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Err(refused(ConfigError::Unplaced { config, fault: Unplaced::Absent })),
                Err(unread) => return Err(unread.into()),
            };
            let packages = python::resources::packages(folder, &text).map_err(refused)?;
            let held = packages.markers().map(|marker| match fs_err::metadata(&marker) {
                Ok(metadata) => Ok(metadata.is_file().then_some(marker)),
                Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
                Err(unread) => Err(unread),
            });
            let held = held.filter_map(Result::transpose).collect::<io::Result<BTreeSet<_>>>()?;
            Ok(packages.path(&held))
        }
        let name = &app.id.name;
        let (file, text) = match &app.source {
            Source::Base(Base::Node(package)) if fs_err::exists(&package.folder)? => (tsconfig(Path::new(&package.folder), name)?, typescript::resources::written(record)),
            Source::Base(Base::Python(package)) if fs_err::exists(&package.folder)? => (pyproject(Path::new(&package.folder), name)?, python::resources::written(record)),
            Source::Base(Base::Dotnet(dotnet))
                if let Some((file, namespace)) = csharp::placed(Path::new(&dotnet.project))
                    && fs_err::exists(&dotnet.project)? =>
                (file, csharp::written(record, &namespace)),
            Source::Base(Base::Rust(source)) if fs_err::exists(&source.folder)? => {
                let file = cargo::module(Path::new(&source.folder), source.bin.as_deref()).map_err(|source| EngineError::Module { app: name.clone(), source })?;
                (file, rust::written(record))
            }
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
        let within = place.parent().unwrap_or_else(|| Path::new(""));
        fs_err::create_dir_all(within)?;
        let mut staged = tempfile::Builder::new().permissions(Permissions::from_mode(0o666)).tempfile_in(within)?;
        staged.write_all(wanted)?;
        staged.persist(place).map(drop).map_err(|kept| kept.error)
    }
    let Written { apps } = zirbana_types::read(bytes).map_err(|source| EngineError::Refused { source: DocumentError::Shape(source), written: None })?;
    let placed = iter::zip(&document.apps, apps).map(|(app, Requests { needs })| placed(app, &record(app, needs))).collect::<Result<Vec<_>, _>>()?;
    let files = placed.into_iter().flatten().map(|(file, text)| {
        written(&file.parent().unwrap_or_else(|| Path::new("")).join(".gitignore"), b"*\n")?;
        written(&file, text.as_bytes()).map(|()| file)
    });
    let files = files.collect::<io::Result<Vec<_>>>()?;
    if !files.is_empty() {
        let root = fs_err::canonicalize(".")?;
        written(&zirbana_planner::folder::kept(Scope::User, home, Own::Root { root: &root }), root.as_os_str().as_encoded_bytes())?;
    }
    Ok(files)
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub(crate) mod cargo;
