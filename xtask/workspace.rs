use core::mem;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use cargo_metadata::{Metadata, MetadataCommand};
use gix::Repository;
use gix::bstr::{BString, ByteSlice};
use gix::discover::upwards;
use gix::index::entry::{Mode, Stage};
use gix::objs::tree::EntryKind;
use gix::worktree::stack::state::attributes::Source;
use itertools::Itertools;
use jsonc_parser::{CollectOptions, ParseOptions, parse_to_ast};
use semver::{Version, VersionReq};
use toml_edit::{DocumentMut, Item, TableLike, Value};
use validated::Validated;
use zirbana_codegen::Artifact;
use zirbana_codegen::declaration::{Bindings, Language, RenderOptions};
use zirbana_document::definition::Document;

use crate::artifacts::{self, Edit};
use crate::error::Failure;

pub(crate) fn write(workspace: &Metadata, version: Option<&Version>, preview: bool) -> Result<(), Failure> {
    let root = workspace.workspace_root.as_std_path();
    let shared = root.join("Cargo.toml");
    let members = workspace.workspace_packages().into_iter().map(|member| member.manifest_path.as_std_path().to_owned());
    let mut manifests = members
        .chain([shared.clone()])
        .unique()
        .map(|path| {
            let source = fs_err::read_to_string(&path)?;
            let manifest = decode(&path, &source)?;
            Ok((path, (source, manifest)))
        })
        .collect::<Validated<BTreeMap<_, _>, Failure>>()
        .ok()
        .map_err(Failure::Diagnostics)?;
    let (field, held) = manifests
        .get_mut(&shared)
        .and_then(|(_, manifest)| {
            let field = manifest.get_mut("workspace")?.get_mut("package")?.get_mut("version")?.as_value_mut()?;
            let held = field.as_str()?.parse::<Version>();
            Some((field, held))
        })
        .ok_or_else(|| Failure::Field { path: shared.clone(), field: "workspace.package.version" })?;
    let version = version.cloned().map_or(held, Ok).map_err(|source| Failure::Version { path: shared, source })?;
    let text = version.to_string();
    substitute(field, &text);
    let manifests = requirements(manifests, &version);
    let (edits, lock) = Validated::from(declarations(root, &text))
        .map3(Validated::from(package_version(package_folder(root, Language::TypeScript).join("package.json"), &text)), Validated::from(lock_drift(workspace)), |declared, package, drift| {
            let lock = drift || !manifests.is_empty();
            (declared.into_iter().chain(package).chain(manifests).collect::<Vec<_>>(), lock)
        })
        .ok()
        .map_err(Failure::Diagnostics)?;

    artifacts::publish(root, &edits, preview, lock.then_some(("update Cargo.lock with Cargo", refresh_lock)))
}

// --- [DECLARATIONS] ---------------------------------------------------------------------

fn package_folder(root: &Path, language: Language) -> PathBuf {
    root.join(match language {
        Language::TypeScript => "packages/javascript/zirbana",
        Language::Python => "packages/python/zirbana",
    })
}

fn declarations(root: &Path, version: &str) -> Result<Vec<Edit>, Failure> {
    let languages = [Language::TypeScript, Language::Python];
    let schema = Document::schema();
    let rendered = Bindings::compile(&schema).and_then(|bindings| bindings.render_all(languages, &RenderOptions { version: Some(version) })).map_err(Failure::Codegen)?;
    let written = rendered
        .into_iter()
        .flat_map(|(language, files)| files.into_iter().map(move |Artifact { path, source }| (package_folder(root, language).join(path), source)))
        .chain([(root.join("zirbana.schema.json"), format!("{}\n", serde_json::to_string_pretty(&schema)?))])
        .collect::<BTreeMap<_, _>>();
    let generated = languages.map(|language| BString::from(format!(":(literal,attr:linguist-generated){}", package_folder(root, language).display())));
    let obsolete = match gix::discover(root) {
        Ok(repository) => stale(root, &repository, &generated, &written, |bytes| languages.iter().any(|language| bytes.starts_with(language.header().as_bytes())))?,
        Err(source) => {
            let absent = matches!(source.downcast_any_ref::<upwards::Error>(), Some(upwards::Error::NoGitRepository { .. }));
            root.ancestors()
                .try_for_each(|directory| match fs_err::symlink_metadata(directory.join(".git")) {
                    Err(missing) if missing.kind() == ErrorKind::NotFound => Ok(()),
                    Ok(_) => Err(io::Error::other("invalid Git repository")),
                    Err(error) => Err(error),
                })
                .ok()
                .filter(|()| absent)
                .ok_or_else(|| Failure::Git { path: root.to_owned(), source })?;
            Vec::new()
        }
    };
    let updates = written
        .into_iter()
        .map(|(path, source)| Ok(Edit::replace(path.clone(), artifacts::read(&path)?, source)))
        .filter_map(Result::transpose)
        .collect::<Validated<Vec<_>, Failure>>()
        .ok()
        .map_err(Failure::Diagnostics)?;
    Ok(updates.into_iter().chain(obsolete).collect())
}

fn stale(root: &Path, repository: &Repository, generated: &[BString], written: &BTreeMap<PathBuf, String>, header: impl Fn(&[u8]) -> bool) -> Result<Vec<Edit>, Failure> {
    let context = |source| Failure::Git { path: root.to_owned(), source };
    let head = repository.find_tree(repository.head_tree_id_or_empty().map_err(context)?).map_err(context)?;
    let index = repository.index_or_empty().map_err(context)?;
    let mut generated = repository.pathspec(false, generated, false, &index, Source::WorktreeThenIdMapping).map_err(context)?;
    index
        .entries()
        .iter()
        .filter(|entry| entry.mode == Mode::FILE && entry.stage() == Stage::Unconflicted)
        .filter_map(|entry| {
            let relative = entry.path(&index);
            generated.is_included(relative, Some(false)).then(|| repository.workdir_path(relative)).flatten().map(|path| (entry, relative, path))
        })
        .filter(|(_, _, path)| !written.contains_key(path))
        .map(|(entry, relative, path)| {
            let committed = head.lookup_entry(relative.split_str("/")).map_err(context)?;
            if !committed.is_some_and(|stored| stored.mode().kind() == EntryKind::Blob && stored.object_id() == entry.id) {
                return Ok(None);
            }
            match fs_err::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_file() && metadata.permissions().mode() & 0o111 == 0 && fs_err::canonicalize(&path)? == path => {
                    let mut blob = repository.find_blob(entry.id).map_err(context)?;
                    if !header(&blob.data) {
                        return Ok(None);
                    }
                    let same = artifacts::read(&path)?.is_some_and(|working| working == blob.data);
                    Ok(same.then(|| Edit::remove(path, blob.take_data())))
                }
                Err(missing) if missing.kind() == ErrorKind::NotFound => Ok(None),
                Ok(_) => Ok(None),
                Err(source) => Err(source.into()),
            }
        })
        .filter_map(Result::transpose)
        .collect::<Validated<Vec<_>, Failure>>()
        .ok()
        .map_err(Failure::Diagnostics)
}

// --- [VERSION] --------------------------------------------------------------------------

fn requirements(manifests: BTreeMap<PathBuf, (String, DocumentMut)>, version: &Version) -> Vec<Edit> {
    let inherited = manifests
        .iter()
        .filter(|(_, (_, manifest))| manifest.get("package").and_then(|package| package.get("version")).and_then(|inheritance| inheritance.get("workspace")).and_then(Item::as_bool) == Some(true))
        .map(|(path, _)| path.with_file_name(""))
        .collect::<BTreeSet<_>>();
    manifests
        .into_iter()
        .filter_map(|(path, (before, mut manifest))| {
            require(manifest.as_table_mut(), &path.with_file_name(""), &inherited, version);
            Edit::replace(path, Some(before.into_bytes()), manifest.to_string())
        })
        .collect()
}

fn require(table: &mut dyn TableLike, base: &Path, inherited: &BTreeSet<PathBuf>, version: &Version) {
    let follows = table.get("path").and_then(Item::as_str).and_then(|path| gix::path::normalize(base.join(path).into(), base)).is_some_and(|path| inherited.contains(&*path));
    table
        .get_mut("version")
        .and_then(Item::as_value_mut)
        .filter(|held| follows && held.as_str().and_then(|text| text.parse::<VersionReq>().ok()).is_none_or(|requirement| !requirement.matches(version)))
        .into_iter()
        .for_each(|held| substitute(held, &format!("={version}")));
    table.iter_mut().filter_map(|(_, item)| item.as_table_like_mut()).for_each(|nested| require(nested, base, inherited, version));
}

fn package_version(path: PathBuf, version: &str) -> Result<Option<Edit>, Failure> {
    let before = fs_err::read_to_string(&path)?;
    let token = parse_to_ast(&before, &CollectOptions::default(), &ParseOptions::default())
        .map_err(|source| Failure::Json { path: path.clone(), source })?
        .value
        .as_ref()
        .and_then(jsonc_parser::ast::Value::as_object)
        .and_then(|package| package.get_string("version"))
        .map(|held| held.range.start..held.range.end)
        .ok_or_else(|| Failure::Field { path: path.clone(), field: "a string version" })?;
    let mut after = before.clone();
    after.replace_range(token, &format!("\"{version}\""));
    Ok(Edit::replace(path, Some(before.into_bytes()), after))
}

fn lock_drift(workspace: &Metadata) -> Result<bool, Failure> {
    let path = workspace.workspace_root.as_std_path().join("Cargo.lock");
    let source = match fs_err::read_to_string(&path) {
        Err(absent) if absent.kind() == ErrorKind::NotFound => String::new(),
        source => source?,
    };
    let lock = decode(&path, &source)?;
    let held = lock
        .get("package")
        .and_then(Item::as_array_of_tables)
        .into_iter()
        .flatten()
        .filter(|package| !package.contains_key("source"))
        .filter_map(|package| package.get("name")?.as_str().zip(package.get("version")?.as_str()))
        .collect::<BTreeSet<_>>();
    Ok(workspace.workspace_packages().into_iter().any(|member| !held.contains(&(member.name.as_str(), member.version.to_string().as_str()))))
}

fn refresh_lock(root: &Path) -> Result<(), Failure> {
    let program = PathBuf::from(MetadataCommand::new().cargo_command().get_program());
    let output = Command::new(&program).current_dir(root).args(["update", "--workspace"]).output().map_err(|source| Failure::Cargo { program: program.clone(), source })?;
    output.status.exit_ok().map_err(|source| Failure::Lock { program, source, stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned() })
}

// --- [TOML] -----------------------------------------------------------------------------

pub(crate) fn decode(path: &Path, source: &str) -> Result<DocumentMut, Failure> { source.parse().map_err(|source| Failure::Toml { path: path.to_owned(), source }) }

pub(crate) fn substitute(value: &mut Value, text: &str) {
    match value.as_str() {
        Some(held) if held == text => {}
        _ => {
            let previous = mem::replace(value, Value::from(text));
            value.decor_mut().clone_from(previous.decor());
        }
    }
}
