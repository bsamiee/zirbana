use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use cargo_metadata::{Dependency, DependencyKind, Metadata, MetadataCommand};
use itertools::Itertools;
use zirbana::app::App;

use super::{Library, Reader, Target, Workspace};
use crate::errors::{ProjectError, inaccessible, refused};

// --- [VALUES] --------------------------------------------------------------------------

const MODULE: &str = Target::Rust.layout().folder;
const LIBRARY: &str = "zirbana-resources";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path, bin: Option<&str>, app: &App) -> Result<Reader, ProjectError> {
    let requested = folder.join("Cargo.toml");
    let manifest = fs_err::tokio::canonicalize(&requested).await.map_err(inaccessible(&requested))?;
    let query = MetadataCommand::new().cargo_path("cargo").manifest_path(&manifest).current_dir(folder).no_deps().cargo_command();
    let packages = workspace.evaluate::<Metadata>(query, &manifest, "Cargo", &[]).await?.packages;
    let package = packages.iter().find(|package| package.manifest_path == manifest);
    let package = package.ok_or_else(|| refused(&manifest, format_args!("declares a workspace and no package. Its packages are: {}", packages.iter().map(|member| &member.name).format(", "))))?;

    let binaries = package.targets.iter().filter(|target| target.is_bin()).collect::<Vec<_>>();
    let library = package.targets.iter().find(|target| target.is_lib() || target.is_rlib() || target.is_dylib());
    let target = match (bin.or(package.default_run.as_deref()), library, binaries.as_slice()) {
        (Some(name), ..) => binaries.iter().copied().find(|target| target.name == name).ok_or_else(|| format!("has no binary `{name}`")),
        (None, Some(library), _) => Ok(library),
        (None, None, [only]) => Ok(*only),
        (None, None, binaries) => {
            let foreign = package.targets.iter().find(|target| binaries.is_empty() && (target.is_cdylib() || target.is_staticlib()));
            foreign.ok_or_else(|| "has no library and no unique binary, so `bin` names one".to_owned())
        }
    };
    let target = target.map_err(|reason| refused(&manifest, format_args!("{reason}. Its binaries are: {}", binaries.iter().map(|binary| &binary.name).format(", "))))?;

    let dependencies = package.dependencies.iter().filter(|dependency| dependency.kind == DependencyKind::Normal);
    let certain = dependencies.clone().filter(|dependency| dependency.rename.is_none() && dependency.target.is_none() && !dependency.optional).collect_vec();
    let requested = certain.iter().flat_map(|Dependency { name, features, uses_default_features, .. }| {
        let named = features.iter().map(|feature| &**feature).chain(uses_default_features.then_some("default"));
        named.map(move |feature| format!("{name}/{feature}"))
    });
    let features = requested.chain(default_features(&package.features).into_iter().filter(|feature| feature.contains('/')).map(str::to_owned)).collect();
    let is_shared = certain.iter().any(|dependency| dependency.name == LIBRARY);
    let file = target.src_path.with_file_name(MODULE).with_extension("rs");
    let reader = Reader { features, ..Reader::within(file.with_file_name("").as_std_path(), Target::Rust, if is_shared { Library::Referenced } else { Library::Embedded }) };
    let is_serialized = reader.features.contains("serde/derive") || app.resources.values().all(|request| request.message().is_none());
    is_serialized.ok_or_else(|| refused(&manifest, "needs `serde` with its feature `derive` under `[dependencies]`, for the types of its messages"))?;
    let library = library.filter(|library| library.name == MODULE).map(|_| "its library".to_owned());
    let dependency = dependencies.clone().find(|dependency| dependency.rename.as_deref().unwrap_or(&dependency.name) == MODULE).map(|dependency| format!("its dependency `{}`", dependency.name));
    let module = fs_err::tokio::try_exists(&file).await.map_err(inaccessible(file.as_std_path()))?.then(|| format!("its own module `{file}`"));
    match library.or(dependency).or(module) {
        Some(holder) => Err(ProjectError::Taken { target: reader.path, holder }),
        None => Ok(reader),
    }
}

fn default_features(declared: &BTreeMap<String, Vec<String>>) -> BTreeSet<&str> {
    let mut pending = vec!["default"];
    let mut enabled = BTreeSet::new();
    while let Some(feature) = pending.pop() {
        pending.extend(enabled.insert(feature).then(|| declared.get(feature)).flatten().into_iter().flatten().map(String::as_str));
    }
    enabled
}
