use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process;

use cargo_metadata::{Metadata, MetadataCommand};
use clap::Parser;
use semver::Version;
use serde_json::{Map, Value};
use toml_edit::{DocumentMut, Item, TableLike};
use validated::Validated;
use zirbana_codegen::declaration::{Bindings, Language};
use zirbana_document::definition::Document;

use crate::{artifacts, catalog};
use crate::error::{VersionError, XtaskError};

#[derive(Debug, Parser)]
enum Command {
    #[command(about = "Generate the document schema and declaration packages")]
    Write {
        #[arg(long)]
        version: Option<Version>,
    },
    #[command(about = "Resolve the catalog's image tags to multi-platform digests")]
    Bump,
}

pub(crate) fn run() -> Result<(), XtaskError> {
    let command = Command::parse();
    let workspace = MetadataCommand::new().current_dir(env!("CARGO_MANIFEST_DIR")).no_deps().exec().map_err(VersionError::from)?;
    match command {
        Command::Write { version } => write(&workspace, version),
        Command::Bump => catalog::bump(&workspace),
    }
}

fn write(workspace: &Metadata, requested: Option<Version>) -> Result<(), XtaskError> {
    let root = workspace.workspace_root.as_std_path();
    let version = requested.as_ref().or_else(|| workspace.root_package().map(|member| &member.version)).ok_or(VersionError::Missing)?;
    let javascript = root.join("packages/javascript/zirbana");
    let python = root.join("packages/python/zirbana");
    let schema = Document::schema();
    let description = Bindings::compile(&schema).map_err(XtaskError::Unwritten)?;
    let modules = [(&javascript, Language::TypeScript), (&python, Language::Python)]
        .into_iter()
        .map(|(package, language)| {
            description.render(language).map_or_else(Validated::Fail, |files| Validated::Good(files.into_iter().map(move |(path, body)| (package.join(path), body)).collect::<Vec<_>>()))
        })
        .collect::<Validated<Vec<_>, _>>()
        .ok()
        .map_err(XtaskError::Unwritten)?;
    let manifest = javascript.join("package.json");
    let mut npm: Map<String, Value> = serde_json::from_slice(&fs_err::read(&manifest)?)?;
    let release = Value::String(version.to_string());
    let edited = (npm.get("version") != Some(&release))
        .then(|| {
            npm.insert("version".to_owned(), release);
            serde_json::to_string_pretty(&npm).map(|text| (manifest, format!("{text}\n")))
        })
        .transpose()?;
    let python_version = format!("__all__ = [\"version\"]\n\nversion = \"{version}\"\n");
    let files = modules
        .into_iter()
        .flatten()
        .chain(edited)
        .chain([(python.join("python/zirbana/_generated/_version.py"), python_version), (root.join("zirbana.schema.json"), format!("{}\n", serde_json::to_string_pretty(&schema)?))])
        .collect::<BTreeMap<PathBuf, _>>();

    let manifests = requested.as_ref().map(|version| manifests(workspace, version)).transpose()?;
    manifests.into_iter().flatten().try_for_each(|(path, text)| artifacts::replace(&path, &text))?;
    requested.as_ref().map(|_| refresh_lock(root)).transpose()?;
    artifacts::publish(&files, [(javascript.join("generated"), "ts", "//"), (python.join("python/zirbana/_generated"), "py", "#")])
}

fn manifests(metadata: &Metadata, version: &Version) -> Result<BTreeMap<PathBuf, String>, VersionError> {
    let root = metadata.workspace_root.as_std_path();
    let path = root.join("Cargo.toml");
    let mut manifests = metadata
        .workspace_packages()
        .into_iter()
        .map(|member| {
            let path = member.manifest_path.as_std_path().to_owned();
            let manifest: DocumentMut = fs_err::read_to_string(&path)?.parse()?;
            Ok::<_, VersionError>((path, (member, manifest)))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let members = manifests
        .iter()
        .filter_map(|(path, (member, manifest))| {
            let inherited = manifest.get("package").and_then(|package| package.get("version")).and_then(|version| version.get("workspace")).and_then(Item::as_bool);
            (inherited == Some(true) && member.publish.as_ref().is_none_or(|registries| !registries.is_empty())).then(|| (path.parent().unwrap_or(root).to_owned(), member.name.as_str().to_owned()))
        })
        .collect::<BTreeSet<_>>();
    let root_manifest = match manifests.get_mut(&path) {
        Some((_, manifest)) => manifest,
        None => return Err(VersionError::Missing),
    };
    let workspace = root_manifest.get_mut("workspace").and_then(Item::as_table_like_mut).ok_or(VersionError::Missing)?;
    let package = workspace.get_mut("package").and_then(Item::as_table_like_mut).ok_or(VersionError::Missing)?;
    let release = version.to_string();
    let requirement = format!("={release}");
    set_version(package, &release);
    update_dependencies(workspace, root, &members, &requirement)?;
    manifests
        .into_iter()
        .map(|(path, (_, mut manifest))| {
            let directory = path.parent().unwrap_or(root);
            update_dependencies(manifest.as_table_mut(), directory, &members, &requirement)?;
            manifest
                .get_mut("target")
                .and_then(Item::as_table_like_mut)
                .into_iter()
                .flat_map(|table| table.iter_mut())
                .filter_map(|(_, target)| target.as_table_like_mut())
                .try_for_each(|target| update_dependencies(target, directory, &members, &requirement))?;
            Ok((path, manifest.to_string()))
        })
        .collect()
}

fn update_dependencies(manifest: &mut dyn TableLike, directory: &Path, members: &BTreeSet<(PathBuf, String)>, requirement: &str) -> Result<(), VersionError> {
    manifest
        .iter_mut()
        .filter(|(name, _)| matches!(name.get(), "dependencies" | "build-dependencies" | "dev-dependencies"))
        .filter_map(|(_, dependencies)| dependencies.as_table_like_mut())
        .flat_map(|table| table.iter_mut())
        .filter_map(|(name, dependency)| Some((name, dependency.as_table_like_mut()?)))
        .try_for_each(|(name, dependency)| {
            let Some(path) = dependency.get("path").and_then(Item::as_str) else { return Ok(()) };
            let package = dependency.get("package").and_then(Item::as_str).unwrap_or(name.get());
            match members.contains(&(fs_err::canonicalize(directory.join(path))?, package.to_owned())) {
                true => set_version(dependency, requirement),
                false => {}
            }
            Ok(())
        })
}

fn set_version(table: &mut dyn TableLike, text: &str) {
    match table.get_mut("version").and_then(Item::as_value_mut) {
        Some(value) if value.as_str() != Some(text) => {
            let mut replacement = toml_edit::Value::from(text);
            *replacement.decor_mut() = value.decor().clone();
            *value = replacement;
        }
        Some(_) => {}
        None => {
            table.insert("version", toml_edit::value(text));
        }
    }
}

fn refresh_lock(root: &Path) -> Result<(), VersionError> {
    let status = process::Command::new(MetadataCommand::new().cargo_command().get_program()).current_dir(root).args(["update", "--workspace"]).status()?;
    status.success().then_some(()).ok_or(VersionError::Lock(status))
}
