use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, MetadataCommand, Package, Target};

use super::{on, run, tool};
use crate::application::{ProjectError, Toolchain};
use crate::error::{RustModuleHolder, ToolFailure};

const MODULE: &str = "backend";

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
                let command = MetadataCommand::new().manifest_path(&manifest).current_dir(project).no_deps().cargo_command();
                let output = run(command, &manifest, "Cargo", toolchain, None).await?;
                let stdout = String::from_utf8_lossy(&output.stdout);
                let json = stdout.lines().find(|line| line.starts_with('{')).ok_or_else(|| tool(&manifest, "Cargo")(ToolFailure::Incomplete("metadata document")))?;
                let metadata: cargo_metadata::Metadata = zirbana_document::wire::read(json.as_bytes()).map_err(|source| tool(&manifest, "Cargo")(ToolFailure::Output(source)))?;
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
        let holder = library
            .filter(|library| taken(&library.name))
            .map(|_| RustModuleHolder::Library)
            .or_else(|| dependency.map(|dependency| RustModuleHolder::Dependency(dependency.rename.as_ref().unwrap_or(&dependency.name).clone())));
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
        let directory = target.src_path.parent().map_or(project, cargo_metadata::camino::Utf8Path::as_std_path);
        let existing = directory.join(MODULE).with_extension("rs");
        if fs_err::tokio::try_exists(&existing).await.map_err(on(&existing))? { Err(conflict(RustModuleHolder::Module(existing))) } else { Ok(Some(directory.join(MODULE).join("mod.rs"))) }
    }
}

fn library(target: &Target) -> bool { target.is_lib() || target.is_rlib() || target.is_dylib() }
