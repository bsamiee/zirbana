use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cargo_metadata::{DependencyKind, Metadata, MetadataCommand, Package};
use itertools::Itertools;

use super::{Library, Toolchain, decode, run};
use crate::errors::{ProjectError, refused, unread};

// --- [VALUES] --------------------------------------------------------------------------

const MODULE: &str = "resources";
const LIBRARY: &str = "zirbana-resources";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Projects(BTreeMap<PathBuf, Package>);

impl Projects {
    pub(super) async fn locate(&mut self, folder: &Path, bin: Option<&str>, toolchain: Toolchain<'_>) -> Result<Option<(PathBuf, Library)>, ProjectError> {
        let requested = folder.join("Cargo.toml");
        let manifest = match fs_err::tokio::canonicalize(&requested).await {
            Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => return Ok(None),
            other => other.map_err(unread(&requested))?,
        };
        let project = manifest.parent().unwrap_or(folder);
        if !self.0.contains_key(&manifest) {
            let mut query = MetadataCommand::new();
            query.manifest_path(&manifest).current_dir(project).no_deps();
            toolchain.path.into_iter().for_each(|_| {
                query.cargo_path("cargo");
            });
            let printed = run(query.cargo_command(), &manifest, "Cargo", toolchain, &[]).await?;
            for package in decode::<Metadata>(&printed, &manifest, "Cargo")?.packages {
                let path = package.manifest_path.as_std_path();
                self.0.insert(fs_err::tokio::canonicalize(path).await.map_err(unread(path))?, package);
            }
        }
        let package = self.0.get(&manifest).ok_or_else(|| refused(&manifest, "declares no package of its own folder"))?;
        let library = package.targets.iter().find(|target| target.is_lib() || target.is_rlib() || target.is_dylib());
        let taken = |name: &str| name.replace('-', "_") == MODULE;
        let dependency = package.dependencies.iter().find(|dependency| dependency.kind == DependencyKind::Normal && taken(dependency.rename.as_deref().unwrap_or(&dependency.name)));
        let holder = library.filter(|library| taken(&library.name)).map(|_| "its library".to_owned()).or_else(|| dependency.map(|dependency| format!("its dependency `{}`", dependency.name)));

        let binaries = package.targets.iter().filter(|target| target.is_bin()).collect::<Vec<_>>();
        let target = match (bin.or(package.default_run.as_deref()), library, binaries.as_slice()) {
            (Some(name), ..) => binaries.iter().copied().find(|target| target.name == name).ok_or_else(|| format!("has no binary `{name}`")),
            (None, Some(library), _) => Ok(library),
            (None, None, [only]) => Ok(*only),
            (None, None, _) => Err("has no library and no unique binary, so `bin` names one".to_owned()),
        };
        let target = target.map_err(|reason| refused(&manifest, format_args!("{reason}. Its binaries are: {}", binaries.iter().map(|binary| &binary.name).format(", "))))?;
        let directory = target.src_path.parent().filter(|parent| !parent.as_str().is_empty()).map_or(project, cargo_metadata::camino::Utf8Path::as_std_path);
        let (existing, written) = (directory.join(MODULE).with_extension("rs"), directory.join(MODULE).join("mod.rs"));
        let module = fs_err::tokio::try_exists(&existing).await.map_err(unread(&existing))?.then(|| format!("its own module `{}`", existing.display()));
        match holder.or(module) {
            Some(holder) => Err(ProjectError::Taken { target: written, holder }),
            None => Ok(Some((written, library_of(package)))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn library_of(package: &Package) -> Library {
    let mut dependencies = package.dependencies.iter().filter(|dependency| dependency.name == LIBRARY && dependency.kind == DependencyKind::Normal);
    dependencies.find(|dependency| dependency.rename.is_none() && dependency.target.is_none() && !dependency.optional).map_or(Library::Embedded, |_| Library::Referenced)
}
