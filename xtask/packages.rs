use core::error::Error;
use std::collections::BTreeSet;
use std::error::Report;
use std::path::{Path, PathBuf};
use std::process::Command;

use itertools::Itertools;
use jsonc_parser::cst::CstRootNode;
use jsonc_parser::{ParseOptions, json};
use nonempty_collections::NEVec;
use semver::Version;
use toml_edit::{DocumentMut, Item, TableLike, value};
use zirbana::project::Document;
use zirbana_bindings::{Bindings, DeclarationError, Language};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn generate(root: &Path, version: Option<Version>) -> Result<(), Box<dyn Error>> {
    let shared = version.as_ref().map_or_else(|| env!("CARGO_PKG_VERSION").to_owned(), Version::to_string);
    version.map(|_| set_version(root, &shared)).transpose()?;
    let schema = Document::schema();
    let failed = |errors: NEVec<DeclarationError>| errors.iter().map(Report::new).join("\n");
    let bindings = Bindings::compile(&schema).map_err(failed)?;
    [Language::TypeScript, Language::Python].into_iter().try_for_each(|language| {
        let written = bindings.render(language, &shared).map_err(failed)?;
        let files = written.into_iter().map(|file| (folder(root, language).join(file.path), file.source)).collect::<Vec<_>>();
        remove_obsolete(language, &files.iter().map(|(path, _)| path.as_path()).collect())?;
        Ok(files.iter().try_for_each(|(path, source)| fs_err::write(path, source))?)
    })
}

fn folder(root: &Path, language: Language) -> PathBuf {
    root.join(match language {
        Language::TypeScript => "sdks/typescript/zirbana",
        Language::Python => "sdks/python/zirbana",
    })
}

fn remove_obsolete(language: Language, written: &BTreeSet<&Path>) -> Result<(), Box<dyn Error>> {
    written.iter().filter_map(|path| path.parent()).unique().try_for_each(|folder| {
        fs_err::read_dir(folder)?.try_for_each(|entry| {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_file() && !written.contains(path.as_path()) && fs_err::read(&path)?.starts_with(language.header().as_bytes()) {
                fs_err::remove_file(path)?;
            }
            Ok(())
        })
    })
}

// --- [VERSION]

fn set_version(root: &Path, version: &str) -> Result<(), Box<dyn Error>> {
    let manifest_path = root.join("Cargo.toml");
    let mut manifest = fs_err::read_to_string(&manifest_path)?.parse::<DocumentMut>()?;
    let workspace = manifest.get_mut("workspace").ok_or("Cargo.toml holds no workspace")?;
    *workspace.get_mut("package").and_then(|package| package.get_mut("version")).ok_or("Cargo.toml states no workspace version")? = value(version);
    let rows = workspace.get_mut("dependencies").and_then(Item::as_table_like_mut).into_iter().flat_map(TableLike::iter_mut);
    rows.filter(|(_, row)| row.get("path").and(row.get("version")).is_some()).filter_map(|(_, row)| row.get_mut("version")).for_each(|held| *held = value(format!("={version}")));
    fs_err::write(manifest_path, manifest.to_string())?;

    let package_path = folder(root, Language::TypeScript).join("package.json");
    let package = CstRootNode::parse(&fs_err::read_to_string(&package_path)?, &ParseOptions::default())?;
    package.object_value().and_then(|fields| fields.get("version")).ok_or("package.json states no version")?.set_value(json!(version));
    fs_err::write(package_path, package.to_string())?;
    Ok(Command::new(env!("CARGO")).current_dir(root).args(["update", "--workspace"]).status()?.exit_ok()?)
}
