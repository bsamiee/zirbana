use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use cargo_metadata::{MetadataCommand, TargetKind};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, derive_more::Display)]
pub(crate) enum Holder {
    #[display("its package")]
    Package,
    #[display("its dependency `{_0}`")]
    Dependency(String),
    #[display("its own module `{}`", _0.display())]
    Module(PathBuf),
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub(crate) enum Unrooted {
    #[error("`cargo metadata` could not read `{}`", manifest.display())]
    Metadata { manifest: PathBuf, source: cargo_metadata::Error },
    #[error("`{}` declares no package of its own folder", manifest.display())]
    Unpackaged { manifest: PathBuf },
    #[error("{holder} takes the name `backend`, which the module of its resources holds")]
    Backend { holder: Holder },
    #[error("its package holds no library and {}", bin.as_ref().map_or_else(|| "no one binary, which `bin` must name".to_owned(), |bin| format!("no binary `{bin}`")))]
    Rootless { bin: Option<String> },
    #[error(transparent)]
    File(#[from] std::io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn module(folder: &Path, bin: Option<&str>) -> Result<PathBuf, Unrooted> {
    let manifest = fs_err::canonicalize(folder.join("Cargo.toml"))?;
    let metadata = MetadataCommand::new().manifest_path(&manifest).no_deps().exec().map_err(|source| Unrooted::Metadata { manifest: manifest.clone(), source })?;
    let package = metadata.packages.into_iter().find(|package| package.manifest_path.as_std_path() == manifest);
    let package = package.ok_or_else(|| Unrooted::Unpackaged { manifest: manifest.clone() })?;
    let reached = |name: &str| name.replace('-', "_") == "backend";
    let dependency = package.dependencies.iter().find(|dependency| reached(dependency.rename.as_deref().unwrap_or(&dependency.name)));
    let holder = reached(&package.name).then_some(Holder::Package).or_else(|| dependency.map(|dependency| Holder::Dependency(dependency.name.clone())));
    if let Some(holder) = holder {
        return Err(Unrooted::Backend { holder });
    }
    let library = package
        .targets
        .iter()
        .find(|target| target.kind.iter().any(|kind| matches!(kind, TargetKind::Lib | TargetKind::RLib | TargetKind::DyLib | TargetKind::CDyLib | TargetKind::StaticLib | TargetKind::ProcMacro)));
    let binaries = package.targets.iter().filter(|target| target.is_bin()).collect::<Vec<_>>();
    let root = match (library, bin.or(package.default_run.as_deref()), binaries.as_slice()) {
        (Some(library), _, _) => Some(library),
        (None, Some(named), binaries) => binaries.iter().find(|binary| binary.name == named).copied(),
        (None, None, [binary]) => Some(*binary),
        (None, None, _) => None,
    };
    let root = root.ok_or_else(|| Unrooted::Rootless { bin: bin.map(str::to_owned) })?;
    let within = root.src_path.parent().map_or(folder, |within| within.as_std_path());
    let written = match fs_err::read(within.join("backend/.gitignore")) {
        Ok(ignored) => ignored == b"*\n",
        Err(absent) if absent.kind() == ErrorKind::NotFound => false,
        Err(unread) => return Err(unread.into()),
    };
    let held = match (fs_err::exists(within.join("backend.rs"))?, fs_err::exists(within.join("backend"))? && !written) {
        (true, _) => Some(within.join("backend.rs")),
        (false, true) => Some(within.join("backend")),
        (false, false) => None,
    };
    match held {
        Some(module) => Err(Unrooted::Backend { holder: Holder::Module(module) }),
        None => Ok(within.join("backend/mod.rs")),
    }
}
