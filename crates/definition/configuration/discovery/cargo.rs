use core::iter;
use std::collections::BTreeSet;
use std::fs::Metadata;
use std::path::Path;

use cargo_metadata::semver::{Version, VersionReq};
use cargo_metadata::{DependencyKind, MetadataCommand, Package, Target};
use itertools::Itertools;
use zirbana::app::App;

use super::{Workspace, first};
use crate::errors::{ProjectError, inaccessible, refused, taken};
use crate::messages::Messages;
use crate::reachability::reachable;
use crate::reader::{Language, Reader};
use crate::rust::{LAYOUT, RELEASES};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path, bin: Option<&str>, app: &App) -> Result<Reader, ProjectError> {
    let requested = folder.join("Cargo.toml");
    let manifest = &fs_err::tokio::canonicalize(&requested).await.map_err(inaccessible(&requested))?;
    let query = MetadataCommand::new().cargo_path("cargo").manifest_path(manifest).current_dir(folder).no_deps().cargo_command();
    let packages = workspace.evaluate::<cargo_metadata::Metadata>(query, manifest, "Cargo", &[]).await?.packages;
    let package = packages.iter().find(|package| package.manifest_path == *manifest);
    let package = package.ok_or_else(|| refused(manifest, format_args!("declares a workspace and no package. Its packages are: {}", packages.iter().map(|member| &member.name).format(", "))))?;

    let dependencies = package.dependencies.iter().filter(|dependency| dependency.kind == DependencyKind::Normal).collect_vec();
    let certain = dependencies.iter().filter(|dependency| dependency.rename.is_none() && dependency.target.is_none() && !dependency.optional && admits_release(&dependency.name, &dependency.req));
    let requested = certain.flat_map(|dependency| {
        let features = dependency.features.iter().map(String::as_str).chain(dependency.uses_default_features.then_some("default"));
        iter::once(dependency.name.clone()).chain(features.map(move |feature| format!("{}/{feature}", dependency.name)))
    });
    let enabled = reachable(["default"], |feature| package.features.get(feature).into_iter().flatten().map(String::as_str));
    let features = requested.chain(enabled.into_iter().filter(|feature| feature.contains('/')).map(str::to_owned)).collect::<BTreeSet<_>>();
    let messages = Messages::from(app).types;
    let needed = [(!messages.declarations.is_empty(), "serde/derive", "`serde` with its feature `derive`"), (messages.holds_json(), "serde_json", "`serde_json`")];
    let missing = needed.into_iter().find(|(is_needed, feature, _)| *is_needed && !features.contains(*feature));
    missing.map_or(Ok(()), |(.., dependency)| Err(refused(manifest, format_args!("needs {dependency} under `[dependencies]`, for the types of its messages"))))?;

    let source = target(manifest, package, bin)?.src_path.with_file_name(LAYOUT.folder);
    let own = package.targets.iter().any(|target| is_linked(target) && target.name == LAYOUT.folder).then(|| "its library".to_owned());
    let dependency = dependencies.iter().find(|dependency| dependency.rename.as_deref().unwrap_or(&dependency.name) == LAYOUT.folder);
    let dependency = dependency.map(|dependency| format!("its dependency `{}`", dependency.name));
    let module = first([source.with_extension("rs").into()], Metadata::is_file)?.map(|module| format!("its own module `{}`", module.display()));
    own.or(dependency).or(module).map_or(Ok(()), |holder| Err(taken(source.as_std_path(), holder)))?;
    Ok(Reader::within(source.with_file_name("").as_std_path(), Language::Rust, features))
}

fn target<'package>(manifest: &Path, package: &'package Package, bin: Option<&str>) -> Result<&'package Target, ProjectError> {
    let binaries = package.targets.iter().filter(|target| target.is_bin()).collect_vec();
    let library = package.targets.iter().find(|target| is_linked(target));
    let selected = match (bin.or(package.default_run.as_deref()), library, binaries.as_slice()) {
        (Some(name), ..) => binaries.iter().copied().find(|target| target.name == name).ok_or_else(|| format!("has no binary `{name}`")),
        (None, Some(library), _) => Ok(library),
        (None, None, &[only]) => Ok(only),
        (None, None, []) if let Some(foreign) = package.targets.iter().find(|target| target.is_cdylib() || target.is_staticlib()) => Ok(foreign),
        (None, None, _) => Err("has no library and no unique binary, so `bin` names one".to_owned()),
    };
    selected.map_err(|reason| refused(manifest, format_args!("{reason}. Its binaries are: {}", binaries.iter().map(|binary| &binary.name).format(", "))))
}

fn admits_release(name: &str, requirement: &VersionReq) -> bool {
    let mut releases = RELEASES.iter().filter(|(dependency, _)| *dependency == name);
    let patches = || requirement.comparators.iter().filter_map(|comparator| comparator.patch).chain([0, u64::MAX]);
    releases.all(|(_, [major, minor])| patches().any(|patch| requirement.matches(&Version::new(*major, *minor, patch))))
}

fn is_linked(target: &Target) -> bool { target.is_lib() || target.is_rlib() || target.is_dylib() }
