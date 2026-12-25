use std::path::Path;

use cargo_metadata::{DependencyKind, Metadata, MetadataCommand};
use itertools::Itertools;
use zirbana_filesystem::existing;

use super::{GeneratedFile, Library, Target, Workspace};
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const MODULE: &str = "resources";
const LIBRARY: &str = "zirbana-resources";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn locate(workspace: &Workspace<'_>, folder: &Path, bin: Option<&str>) -> Result<Option<GeneratedFile>, ProjectError> {
    let requested = folder.join("Cargo.toml");
    let Some(manifest) = existing(fs_err::tokio::canonicalize(&requested).await).map_err(unread(&requested))? else { return Ok(None) };
    let query = MetadataCommand::new().cargo_path("cargo").manifest_path(&manifest).current_dir(folder).no_deps().cargo_command();
    let packages = workspace.evaluated::<Metadata>(query, &manifest, "Cargo", &[]).await?.packages;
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

    let mut dependencies = package.dependencies.iter().filter(|dependency| dependency.kind == DependencyKind::Normal);
    let named = |name: &str| name.replace('-', "_") == MODULE;
    let directory = target.src_path.with_file_name(MODULE);
    let (written, file) = (directory.join("mod.rs").into(), directory.with_extension("rs"));
    let library = library.filter(|library| named(&library.name)).map(|_| "its library".to_owned());
    let dependency = dependencies.clone().find(|dependency| named(dependency.rename.as_deref().unwrap_or(&dependency.name))).map(|dependency| format!("its dependency `{}`", dependency.name));
    let module = fs_err::tokio::try_exists(&file).await.map_err(unread(file.as_std_path()))?.then(|| format!("its own module `{file}`"));
    let shared = dependencies.any(|held| held.name == LIBRARY && held.rename.is_none() && held.target.is_none() && !held.optional);
    match library.or(dependency).or(module) {
        Some(holder) => Err(ProjectError::Taken { target: written, holder }),
        None => Ok(Some(GeneratedFile { path: written, target: Target::Rust { library: if shared { Library::Referenced } else { Library::Embedded } } })),
    }
}
