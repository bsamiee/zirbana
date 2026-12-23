use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, MetadataCommand, Package, Target};

use super::{Toolchain, decode, on, run, tool};
use crate::errors::{ProjectError, RustModuleHolder, ToolFailure};

// --- [VALUES] --------------------------------------------------------------------------

const MODULE: &str = "resources";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Projects(BTreeMap<PathBuf, Package>);

impl Projects {
    pub(super) async fn locate(&mut self, folder: &Path, bin: Option<&str>, toolchain: Toolchain<'_>) -> Result<Option<PathBuf>, ProjectError> {
        let requested = folder.join("Cargo.toml");
        let manifest = match fs_err::tokio::canonicalize(&requested).await {
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(None),
            other => other.map_err(on(&requested))?,
        };
        let project = manifest.parent().unwrap_or(folder);
        let package = match self.0.get(&manifest) {
            Some(package) => package,
            None => {
                let mut query = MetadataCommand::new();
                query.manifest_path(&manifest).current_dir(project).no_deps();
                toolchain.path.into_iter().for_each(|_| {
                    query.cargo_path("cargo");
                });
                let output = run(query.cargo_command(), &manifest, "Cargo", toolchain, None).await?;
                let json = output.stdout.split(|byte| *byte == b'\n').find(|line| line.starts_with(b"{")).ok_or_else(|| tool(&manifest, "Cargo")(ToolFailure::Incomplete("metadata document")))?;
                let metadata: cargo_metadata::Metadata = decode(json).map_err(|source| tool(&manifest, "Cargo")(ToolFailure::Output(source)))?;
                for package in metadata.packages {
                    let path = package.manifest_path.as_std_path();
                    let path = fs_err::tokio::canonicalize(path).await.map_err(on(path))?;
                    self.0.insert(path, package);
                }
                self.0.get(&manifest).ok_or_else(|| ProjectError::CargoPackage { manifest: manifest.clone() })?
            }
        };
        let library = package.targets.iter().find(|target| library(target));
        let taken = |name: &str| name.replace('-', "_") == MODULE;
        let conflict = |holder| ProjectError::CargoModule { manifest: manifest.clone(), holder };
        let dependency = package.dependencies.iter().find(|dependency| dependency.kind == DependencyKind::Normal && taken(dependency.rename.as_deref().unwrap_or(&dependency.name)));
        let holder = library.filter(|library| taken(&library.name)).map(|_| RustModuleHolder::Library).or_else(|| dependency.map(|dependency| RustModuleHolder::Dependency(dependency.name.clone())));
        holder.map_or(Ok(()), |holder| Err(conflict(holder)))?;

        let mut binaries = package.targets.iter().filter(|target| target.is_bin());
        let selected = bin.or(package.default_run.as_deref());
        let target = match selected {
            Some(name) => binaries.find(|target| target.name == name),
            None => library.or_else(|| binaries.next().filter(|_| binaries.next().is_none())),
        }
        .ok_or_else(|| ProjectError::CargoTarget {
            manifest: manifest.clone(),
            bin: selected.map(str::to_owned),
            available: package.targets.iter().filter(|target| target.is_bin()).map(|target| target.name.clone()).collect(),
        })?;
        let directory = target.src_path.parent().filter(|parent| !parent.as_str().is_empty()).map_or(project, cargo_metadata::camino::Utf8Path::as_std_path);
        let existing = directory.join(MODULE).with_extension("rs");
        match fs_err::tokio::symlink_metadata(&existing).await {
            Ok(_) => Err(conflict(RustModuleHolder::Module(existing))),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(Some(directory.join(MODULE).join("mod.rs"))),
            Err(source) => Err(on(&existing)(source)),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn library(target: &Target) -> bool { target.is_lib() || target.is_rlib() || target.is_dylib() }
