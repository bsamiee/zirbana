use core::error::Error;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::process::Command;

use cargo_metadata::Metadata;
use itertools::Itertools;
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::CstRootNode;
use semver::Version;
use serde_json::json;
use toml_edit::{DocumentMut, Item, TableLike};
use zirbana::app::App;
use zirbana::project::Document;
use zirbana_bindings::{Bindings, Language};
use zirbana_configuration::{Target, csharp, rust};

use crate::files;

// --- [VALUES] --------------------------------------------------------------------------

const TYPESCRIPT: &str = "sdks/typescript/zirbana";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn generate(workspace: &Metadata, version: Option<&Version>) -> Result<(), Box<dyn Error>> {
    let root = workspace.workspace_root.as_std_path();
    let manifest_path = root.join("Cargo.toml");
    let mut manifest = fs_err::read_to_string(&manifest_path)?.parse::<DocumentMut>()?;
    let current = workspace_version(&manifest)?.parse::<Version>()?;
    let shared = version.unwrap_or(&current).to_string();
    let schema = Document::schema();
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.iter().join("\n"))?;
    let package_path = root.join(TYPESCRIPT).join("package.json");
    let package_source = fs_err::read_to_string(&package_path)?;
    let package = CstRootNode::parse(&package_source, &ParseOptions::default())?;
    let package_version = package.object_value().and_then(|fields| fields.get("version")).ok_or("package.json states no version")?;
    let package_changed = package_version.value().and_then(|value| value.as_string_lit()).and_then(|literal| literal.decoded_value().ok()).as_deref() != Some(shared.as_str());

    version.map(|_| set_version(workspace, &manifest_path, &mut manifest, &shared)).transpose()?;
    package_changed
        .then(|| {
            package_version.set_value(shared.as_str().into());
            files::write(&package_path, &package.to_string())
        })
        .transpose()?;
    let database: App = serde_path_to_error::deserialize(json!({ "id": "app:fixture", "source": { "node": { "path": "." } }, "resources": { "database": { "postgres": {} } } }))?;
    let packages = [(Language::TYPESCRIPT, TYPESCRIPT, Target::TypeScript, "database.ts"), (Language::PYTHON, "sdks/python/zirbana", Target::Python, "python/zirbana/database.py")];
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
    match fs_err::read(path) {
        Ok(existing) if existing == source.as_bytes() => Ok(()),
        Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
        _ => files::write(path, source),
    }
}

fn workspace_version(manifest: &DocumentMut) -> Result<&str, &'static str> {
    manifest.get("workspace").ok_or("Cargo.toml holds no workspace")?.get("package").and_then(|package| package.get("version")).and_then(Item::as_str).ok_or("Cargo.toml states no workspace version")
}

fn remove_obsolete(language: Language, written: &BTreeSet<&Path>) -> Result<(), Box<dyn Error>> {
    written.iter().filter_map(|path| path.parent()).unique().try_for_each(|folder| {
        fs_err::read_dir(folder)?.try_for_each(|entry| {
            let entry = entry?;
            let path = entry.path();
            (entry.file_type()?.is_file() && !written.contains(path.as_path()) && fs_err::read(&path)?.starts_with(language.header.as_bytes())).then(|| fs_err::remove_file(path)).transpose()?;
            Ok(())
        })
    })
}

fn set_version(metadata: &Metadata, manifest_path: &Path, manifest: &mut DocumentMut, version: &str) -> Result<(), Box<dyn Error>> {
    let root = metadata.workspace_root.as_std_path();
    let workspace = manifest.get_mut("workspace").ok_or("Cargo.toml holds no workspace")?;
    let shared = workspace.get_mut("package").and_then(|package| package.get_mut("version")).and_then(Item::as_value_mut).ok_or("Cargo.toml states no workspace version")?;
    let root_changed = files::substitute(shared, version);
    let requirement = format!("={version}");
    let members = metadata.workspace_packages().into_iter().map(|member| member.manifest_path.as_std_path()).collect::<BTreeSet<_>>();
    let rows = workspace.get_mut("dependencies").and_then(Item::as_table_like_mut).into_iter().flat_map(TableLike::iter_mut);
    let changed = rows
        .filter_map(|(_, row)| {
            let dependency = root.join(row.get("path")?.as_str()?).join("Cargo.toml");
            members.contains(dependency.as_path()).then_some(())?;
            row.get_mut("version")?.as_value_mut()
        })
        .fold(root_changed, |dirty, held| files::substitute(held, &requirement) | dirty);
    changed
        .then(|| -> Result<(), Box<dyn Error>> {
            files::write(manifest_path, &manifest.to_string())?;
            Ok(Command::new(env!("CARGO")).current_dir(root).args(["update", "--workspace", "--offline"]).status()?.exit_ok()?)
        })
        .transpose()?;
    Ok(())
}
