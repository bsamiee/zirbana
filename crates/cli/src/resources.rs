//! The file each app reads what its declaration requested through, which every command that starts from a definition writes (decision 471,
//! `SHAPE.md` sections 04 and 05.1).

use core::iter;
use std::collections::BTreeMap;
use std::fs::Permissions;
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;
use zirbana_catalog::Base;
use zirbana_codegen::{App, CodegenError, Need, Setting, csharp, python, rust, typescript};
use zirbana_document::{Document, Source, given, variable};
use zirbana_types::Key;

use crate::{EngineError, Operation};

pub(crate) mod cargo;

/// Each app's requests as its definition wrote them, in the form a fixture takes, by key, in the order of the document's apps.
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

/// Writes the file of each app of `document` whose folder or project file this directory holds, from the document alone, `bytes` being the
/// document as its definition wrote it, which holds each request in the form a fixture takes.
///
/// A TypeScript app takes `zirbana/resources.ts` where its configs place it, a Python app `zirbana/__init__.py` inside the package its
/// `pyproject.toml` names, a C# app `zirbana/Zirbana.g.cs` beside its `.csproj`, and a Rust app `backend/mod.rs` beside the root file of its
/// library or binary, each beside a `.gitignore` of `*`, each written by rename where its bytes differ, so an editor reads no half-written file,
/// readable by every user the umask lets read it, as a file any program writes is. An app whose folder or project file this directory lacks takes
/// none, as one of another repository does, and an app of another base, or of F# or Visual Basic, takes none until its language's writer enters.
/// It returns each file it keeps, in the order of the apps, which `up` prints (decision 474).
pub(crate) fn kept(document: &Document, bytes: &[u8]) -> Result<Vec<PathBuf>, EngineError> {
    let written = serde_path_to_error::deserialize::<_, Written>(&mut serde_json::Deserializer::from_slice(bytes)).map_err(|source| EngineError::Decode { operation: Operation::Read, source })?;
    let mut files = Vec::new();
    // Each app's requests as written beside its decoding, both from the same bytes, so each holds the keys of the other.
    for (app, Requests { needs: requests }) in iter::zip(&document.apps, written.apps) {
        let needs = iter::zip(given(app), requests.into_values()).map(|((key, category, member, variables), request)| (key.clone(), Need { category, member, request, variables }));
        let settings = app.settings.iter().map(|(key, setting)| {
            let secret = match setting {
                zirbana_document::Setting::Plain(_) => false,
                zirbana_document::Setting::Secret => true,
            };
            (key.clone(), Setting { variable: variable(key), secret })
        });
        let record = App { name: app.id.name.clone(), needs: needs.collect(), settings: settings.collect() };
        let placed = match &app.source {
            Source::Base(Base::Node(package)) if fs_err::exists(&package.folder)? => {
                let folder = Path::new(&package.folder);
                // A name that is no UTF-8 is no config's, since a config is named in the text of another or by `tsconfig*.json`.
                let names = fs_err::read_dir(folder)?.map(|entry| entry.map(|entry| entry.file_name().to_str().map(str::to_owned))).collect::<Result<Vec<_>, _>>()?;
                typescript::resources::path(folder, names.into_iter().flatten(), |config| fs_err::read_to_string(config)).and_then(|file| Ok((file, typescript::resources::written(&record)?)))
            }
            Source::Base(Base::Python(package)) if fs_err::exists(&package.folder)? => {
                // A package is a folder holding an `__init__.py`, and one absent, or under a folder that is a file, is no package.
                let held = |marker: &Path| match fs_err::metadata(marker) {
                    Ok(metadata) => Ok(metadata.is_file()),
                    Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(false),
                    Err(unread) => Err(unread),
                };
                python::resources::path(Path::new(&package.folder), |config| fs_err::read_to_string(config), held).and_then(|file| Ok((file, python::resources::written(&record)?)))
            }
            Source::Base(Base::Dotnet(dotnet))
                if let Some((file, namespace)) = csharp::placed(Path::new(&dotnet.project))
                    && fs_err::exists(&dotnet.project)? =>
                csharp::written(&record, &namespace).map(|text| (file, text)).map_err(CodegenError::from),
            Source::Base(Base::Rust(source)) if fs_err::exists(&source.folder)? => {
                let file = cargo::module(Path::new(&source.folder), source.bin.as_deref()).map_err(|source| EngineError::Module { app: app.id.name.clone(), source })?;
                rust::written(&record).map(|text| (file, text)).map_err(CodegenError::from)
            }
            Source::Base(Base::Node(_) | Base::Python(_) | Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => {
                tracing::debug!(app = %app.id.name, "the app takes no file: this directory holds no folder or project file of it, or its base or language has no writer");
                continue;
            }
        };
        let (file, text) = placed.map_err(|source| EngineError::Resources { app: app.id.name.clone(), source })?;
        let within = file.parent().unwrap_or_else(|| Path::new(""));
        fs_err::create_dir_all(within)?;
        for (place, wanted) in [(within.join(".gitignore"), "*\n"), (file.clone(), text.as_str())] {
            match fs_err::read(&place) {
                Ok(held) if held == wanted.as_bytes() => continue,
                Ok(_) => {}
                Err(absent) if absent.kind() == ErrorKind::NotFound => {}
                Err(unread) => return Err(unread.into()),
            }
            // A temporary file is made readable by its owner alone, which a rename keeps, so it asks what `fs::write` asks (`tempfile` 3.27.0).
            let mut staged = tempfile::Builder::new().permissions(Permissions::from_mode(0o666)).tempfile_in(within)?;
            staged.write_all(wanted.as_bytes())?;
            staged.persist(&place).map_err(|kept| kept.error)?;
        }
        files.push(file);
    }
    Ok(files)
}
