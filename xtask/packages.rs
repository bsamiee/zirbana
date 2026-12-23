use core::error::Error;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use cargo_metadata::Metadata;
use itertools::Itertools;
use jsonc_parser::ParseOptions;
use jsonc_parser::cst::CstRootNode;
use semver::Version;
use toml_edit::{DocumentMut, Item, TableLike};
use zirbana::project::Document;
use zirbana_bindings::{Bindings, Language};

use crate::files;

// --- [VALUES] --------------------------------------------------------------------------

const TYPESCRIPT: &str = "sdks/typescript/zirbana";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn generate(workspace: &Metadata, version: Option<&Version>) -> Result<(), Box<dyn Error>> {
    let root = workspace.workspace_root.as_std_path();
    let current = workspace.workspace_packages().into_iter().find(|package| package.name.as_str() == env!("CARGO_PKG_NAME")).map(|package| &package.version).ok_or("workspace has no xtask package")?;
    let shared = version.unwrap_or(current).to_string();
    let schema = Document::schema();
    let bindings = Bindings::compile(&schema).map_err(|errors| errors.iter().join("\n"))?;
    let package_path = root.join(TYPESCRIPT).join("package.json");
    let package_source = fs_err::read_to_string(&package_path)?;
    let package = CstRootNode::parse(&package_source, &ParseOptions::default())?;
    package.object_value().and_then(|fields| fields.get("version")).ok_or("package.json states no version")?.set_value(shared.as_str().into());

    version.filter(|version| *version != current).map(|_| set_version(workspace, &shared)).transpose()?;
    let package_text = package.to_string();
    (package_text != package_source).then(|| files::write(&package_path, &package_text)).transpose()?;
    [(Language::TYPESCRIPT, TYPESCRIPT), (Language::PYTHON, "sdks/python/zirbana")].into_iter().try_for_each(|(language, folder)| {
        let artifacts = bindings.render(language, &shared).into_iter().map(|file| (root.join(folder).join(file.path), file.source)).collect::<Vec<_>>();
        artifacts.iter().try_for_each(|(path, source)| match fs_err::read(path) {
            Ok(existing) if existing.as_slice() == source.as_bytes() => Ok(()),
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => files::write(path, source),
        })?;
        remove_obsolete(language, &artifacts.iter().map(|(path, _)| path.as_path()).collect())
    })
}

fn remove_obsolete(language: Language, written: &BTreeSet<&Path>) -> Result<(), Box<dyn Error>> {
    written.iter().filter_map(|path| path.parent()).unique().try_for_each(|folder| {
        fs_err::read_dir(folder)?.try_for_each(|entry| {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file() && !written.contains(path.as_path()) && fs_err::read(&path)?.starts_with(language.header.as_bytes()) {
                fs_err::remove_file(path)?;
            }
            Ok(())
        })
    })
}

fn set_version(metadata: &Metadata, version: &str) -> Result<(), Box<dyn Error>> {
    let root = metadata.workspace_root.as_std_path();
    let manifest_path = root.join("Cargo.toml");
    let mut manifest = fs_err::read_to_string(&manifest_path)?.parse::<DocumentMut>()?;
    let workspace = manifest.get_mut("workspace").ok_or("Cargo.toml holds no workspace")?;
    let shared = workspace.get_mut("package").and_then(|package| package.get_mut("version")).and_then(Item::as_value_mut).ok_or("Cargo.toml states no workspace version")?;
    files::substitute(shared, version);
    let requirement = format!("={version}");
    let members = metadata.workspace_packages();
    let rows = workspace.get_mut("dependencies").and_then(Item::as_table_like_mut).into_iter().flat_map(TableLike::iter_mut);
    rows.filter_map(|(_, row)| {
        let dependency = root.join(row.get("path")?.as_str()?).join("Cargo.toml");
        members.iter().any(|member| member.manifest_path.as_std_path() == dependency.as_path()).then_some(())?;
        row.get_mut("version")?.as_value_mut()
    })
    .for_each(|held| files::substitute(held, &requirement));
    files::write(&manifest_path, &manifest.to_string())?;
    Ok(Command::new(env!("CARGO")).current_dir(root).args(["update", "--workspace"]).status()?.exit_ok()?)
}
