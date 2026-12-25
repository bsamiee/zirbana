use core::error::Error;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;

use itertools::Itertools;
use serde_json::json;
use zirbana::app::App;
use zirbana::project::{Document, Version};
use zirbana_bindings::{Bindings, Language};
use zirbana_configuration::{Target, csharp, rust};
use zirbana_filesystem::existing;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn generate(root: &Path) -> Result<(), Box<dyn Error>> {
    let shared = Version.to_string();
    let schema = Document::schema();
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.iter().join("\n"))?;
    let database: App = serde_path_to_error::deserialize(json!({ "id": "app:fixture", "source": { "node": { "path": "." } }, "resources": { "database": { "postgres": {} } } }))?;
    let packages = [(Language::TYPESCRIPT, "sdks/typescript/zirbana", Target::TypeScript, "database.ts"), (Language::PYTHON, "sdks/python/zirbana", Target::Python, "python/zirbana/database.py")];
    packages.into_iter().try_for_each(|(language, folder, target, reader)| {
        let rendered = bindings.render(language, "zirbana", &shared).into_iter().map(|file| (file.path, file.source));
        let artifacts = rendered.chain([(reader.into(), target.render(&database))]).map(|(path, source)| (root.join(folder).join(path), source)).collect::<Vec<_>>();
        artifacts.iter().try_for_each(|(path, source)| refresh(path, source))?;
        remove_obsolete(language, &artifacts.iter().map(|(path, _)| path.as_path()).collect())
    })?;
    let libraries = [("crates/definition/resources/connections.rs", rust::library()), ("sdks/dotnet/Zirbana/Connections.g.cs", csharp::library())];
    Ok(libraries.into_iter().try_for_each(|(path, source)| refresh(&root.join(path), &source))?)
}

fn refresh(path: &Path, source: &str) -> io::Result<()> {
    (existing(fs_err::read(path))?.as_deref() != Some(source.as_bytes())).then(|| fs_err::write(path, source)).transpose()?;
    Ok(())
}

fn remove_obsolete(language: Language, written: &BTreeSet<&Path>) -> Result<(), Box<dyn Error>> {
    written.iter().filter_map(|path| path.parent()).unique().try_for_each(|folder| {
        fs_err::read_dir(folder)?.try_for_each(|entry| {
            let entry = entry?;
            let path = entry.path();
            let obsolete = entry.file_type()?.is_file() && !written.contains(path.as_path()) && fs_err::read(&path)?.starts_with(language.header.as_bytes());
            obsolete.then(|| fs_err::remove_file(path)).transpose()?;
            Ok(())
        })
    })
}
