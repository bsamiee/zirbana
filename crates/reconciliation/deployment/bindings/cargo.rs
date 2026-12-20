use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cargo_metadata::{MetadataCommand, TargetKind};
use zirbana_codegen::application::project::RUST_MODULE;

use crate::bindings::{IGNORE_FILE, IGNORE_TEXT};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub enum Holder {
    #[display("its library")]
    Library,
    #[display("its dependency `{_0}`")]
    Dependency(String),
    #[display("its own module `{}`", _0.display())]
    Module(PathBuf),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum Unrooted {
    #[error("`cargo metadata` could not read `{}`", manifest.display())]
    Metadata { manifest: PathBuf, source: cargo_metadata::Error },
    #[error("`{}` declares no package of its own folder", manifest.display())]
    Unpackaged { manifest: PathBuf },
    #[error("{holder} takes the name `{module}`, which the module of its resources holds", module = RUST_MODULE)]
    Backend { holder: Holder },
    #[error("its package holds no library and no one binary, which `bin` must name")]
    Rootless,
    #[error("its package holds no binary `{bin}`")]
    Binless { bin: String },
    #[error(transparent)]
    File(#[from] std::io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn module(folder: &Path, bin: Option<&str>) -> Result<Option<PathBuf>, Unrooted> {
    let manifest = match fs_err::canonicalize(folder.join("Cargo.toml")) {
        Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => None,
        found => Some(found?),
    };
    manifest
        .map(|manifest| {
            let metadata = MetadataCommand::new().manifest_path(&manifest).current_dir(manifest.parent().unwrap_or(folder)).no_deps().exec()
                .map_err(|source| Unrooted::Metadata { manifest: manifest.clone(), source })?;
            let package = metadata.packages.into_iter().find(|package| package.manifest_path.as_std_path() == manifest);
            let package = package.ok_or_else(|| Unrooted::Unpackaged { manifest: manifest.clone() })?;
            let reached = |name: &str| name.replace('-', "_") == RUST_MODULE;
            let library = package.targets.iter().find(|target| {
                target.kind.iter().any(|kind| matches!(kind, TargetKind::Lib | TargetKind::RLib | TargetKind::DyLib | TargetKind::CDyLib | TargetKind::StaticLib | TargetKind::ProcMacro))
            });
            let dependency = package.dependencies.iter().find(|dependency| {
                dependency.kind == cargo_metadata::DependencyKind::Normal && reached(dependency.rename.as_deref().unwrap_or(&dependency.name))
            });
            let holder = library.filter(|library| reached(&library.name)).map(|_| Holder::Library).or_else(|| dependency.map(|dependency| Holder::Dependency(dependency.name.clone())));
            holder.map_or(Ok(()), |holder| Err(Unrooted::Backend { holder }))?;
            let mut binaries = package.targets.iter().filter(|target| target.is_bin());
            let named = bin.or(package.default_run.as_deref()).map(|name| binaries.clone().find(|binary| binary.name == name).ok_or_else(|| Unrooted::Binless { bin: name.to_owned() })).transpose()?;
            let root = library.or(named).or_else(|| binaries.next().filter(|_| binaries.next().is_none())).ok_or(Unrooted::Rootless)?;
            let within = root.src_path.parent().map_or(folder, |within| within.as_std_path());
            let (file, module) = (within.join(format!("{RUST_MODULE}.rs")), within.join(RUST_MODULE));
            let written = match fs_err::read(module.join(IGNORE_FILE)) {
                Err(absent) if matches!(absent.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => false,
                ignored => ignored? == IGNORE_TEXT,
            };
            match (fs_err::exists(&file)?, fs_err::exists(&module)? && !written) {
                (true, _) => Err(Unrooted::Backend { holder: Holder::Module(file) }),
                (false, true) => Err(Unrooted::Backend { holder: Holder::Module(module) }),
                (false, false) => Ok(module.join("mod.rs")),
            }
        })
        .transpose()
}
