//! The file each app reads what its declaration requested through, which every command that starts from a definition writes (decision 471,
//! `SHAPE.md` sections 04 and 05.1).

use std::io::{ErrorKind, Write as _};
use std::path::Path;

use serde::Deserialize as _;
use serde_json::Value;
use tempfile::NamedTempFile;
use zirbana_catalog::Base;
use zirbana_codegen::{App, Need, Needed, Setting, csharp, python, rust, typescript};
use zirbana_document::{Document, Source, given, variable};

use crate::{EngineError, Operation};

pub(crate) mod cargo;

/// Writes the file of each app of `document` whose folder or project file this directory holds, from the document alone, `bytes` being the
/// document as its definition wrote it, which holds each request in the form a fixture takes.
///
/// A TypeScript app takes `zirbana/resources.ts` where its configs place it, a .NET app `zirbana/Zirbana.g.cs` beside its project file, and a
/// Rust app `backend/mod.rs` beside the root file of its library or binary, each beside a `.gitignore` of `*`, each written by rename where its
/// bytes differ, so an editor reads no half-written file. An app whose folder or project file this directory lacks takes none, as one of another
/// repository does, and an app of another base takes none until its language's writer enters.
pub(crate) fn kept(document: &Document, bytes: &[u8]) -> Result<(), EngineError> {
    let mut json = serde_json::Deserializer::from_slice(bytes);
    let raw = Value::deserialize(&mut json)?;
    for (index, app) in document.apps.iter().enumerate() {
        let needs = given(app).map(|(key, category, member, variables)| {
            let request = raw.pointer(&format!("/apps/{index}/needs/{key}")).cloned().unwrap_or_default();
            (key.clone(), Need { needed: Needed::Share { category, member, request }, variables })
        });
        let settings = app.settings.iter().map(|(key, setting)| {
            let secret = match setting {
                zirbana_document::Setting::Plain(_) => false,
                zirbana_document::Setting::Secret => true,
            };
            (key.clone(), Setting { variable: variable(key), secret })
        });
        let record = App { name: app.id.name.clone(), needs: needs.collect(), settings: settings.collect() };
        let refused = |source| EngineError::Resources { app: app.id.name.clone(), source };
        let printed = |source| EngineError::Io { operation: Operation::Print("an app's file"), source: std::io::Error::other(source) };
        let (file, text) = match &app.source {
            Source::Base(Base::Node(package)) if fs_err::exists(&package.folder)? => {
                let folder = Path::new(&package.folder);
                // A name that is no UTF-8 is no config's, since a config is named in the text of another or by `tsconfig*.json`.
                let names = fs_err::read_dir(folder)?.map(|entry| entry.map(|entry| entry.file_name().to_str().map(str::to_owned))).collect::<Result<Vec<_>, _>>()?;
                let file = typescript::resources::path(folder, names.into_iter().flatten(), |config| fs_err::read_to_string(config)).map_err(refused)?;
                (file, typescript::resources::written(&record).map_err(printed)?)
            }
            Source::Base(Base::Python(package)) if fs_err::exists(&package.folder)? => {
                // A folder `src/<package>` holds the package, and one absent, or under a `src` that is a file, leaves it at the app's root.
                let held = |folder: &Path| match fs_err::metadata(folder) {
                    Ok(metadata) => Ok(metadata.is_dir()),
                    Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(false),
                    Err(unread) => Err(unread),
                };
                let file = python::resources::path(Path::new(&package.folder), |config| fs_err::read_to_string(config), held).map_err(refused)?;
                (file, python::resources::written(&record).map_err(printed)?)
            }
            Source::Base(Base::Dotnet(dotnet)) if fs_err::exists(&dotnet.project)? => {
                let project = Path::new(&dotnet.project);
                (csharp::path(project), csharp::written(&record, project).map_err(refused)?)
            }
            Source::Base(Base::Rust(source)) if fs_err::exists(&source.folder)? => {
                let text = rust::written(&record).map_err(refused)?;
                let file = cargo::module(Path::new(&source.folder), source.bin.as_deref()).map_err(|source| EngineError::Module { app: app.id.name.clone(), source })?;
                (file, text)
            }
            Source::Base(Base::Node(_) | Base::Python(_) | Base::Dotnet(_) | Base::Rust(_)) | Source::Files(_) | Source::Image(_) => {
                tracing::debug!(app = %app.id.name, "the app takes no file: this directory holds no folder or project file of it, or its base has no writer");
                continue;
            }
        };
        let within = file.parent().unwrap_or_else(|| Path::new(""));
        fs_err::create_dir_all(within)?;
        for (place, wanted) in [(within.join(".gitignore"), "*\n"), (file.clone(), text.as_str())] {
            match fs_err::read(&place) {
                Ok(held) if held == wanted.as_bytes() => continue,
                Ok(_) => {}
                Err(absent) if absent.kind() == ErrorKind::NotFound => {}
                Err(unread) => return Err(unread.into()),
            }
            let mut staged = NamedTempFile::new_in(within)?;
            staged.write_all(wanted.as_bytes())?;
            staged.persist(&place).map_err(|kept| kept.error)?;
        }
    }
    Ok(())
}
