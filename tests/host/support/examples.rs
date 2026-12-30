use core::error::Error;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Stdio;

use tempfile::TempDir;
use tokio::process::Command;
use walkdir::WalkDir;

use super::succeeded;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");

const PACKAGES: [&str; 3] = ["Zirbana", "Zirbana.Definition", "Zirbana.Engine"];

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn copy(example: &str, folder: &Path) -> Result<(), Box<dyn Error>> {
    let source = Path::new(ROOT).join("examples").join(example);
    let ignored = fs_err::read_to_string(source.join(".gitignore"))?;
    let ignored = ignored.lines().map(|line| line.trim_end_matches('/')).collect::<BTreeSet<_>>();
    let entries = WalkDir::new(&source).into_iter().filter_entry(|entry| entry.file_name().to_str().is_some_and(|name| !ignored.contains(name)));
    for entry in entries {
        let entry = entry?;
        let target = folder.join(entry.path().strip_prefix(&source)?);
        if entry.file_type().is_dir() { fs_err::create_dir_all(target)? } else { fs_err::copy(entry.path(), target).map(drop)? }
    }
    Ok(())
}

pub(crate) async fn pack(folder: &Path, engines: Option<&Path>) -> Result<(), Box<dyn Error>> {
    let built = TempDir::new()?;
    for package in PACKAGES {
        let mut packing = Command::new("dotnet");
        packing.arg("pack").arg(Path::new(ROOT).join("sdks/dotnet").join(package)).args([concat!("-p:Version=", env!("CARGO_PKG_VERSION")), "--nologo", "--disable-build-servers"]);
        packing.args(engines.map(|engines| format!("-p:EngineRuntimes={}", engines.display())));
        packing.arg("--artifacts-path").arg(built.path()).arg("--output").arg(folder.join("vendor/zirbana"));
        succeeded(packing.stdin(Stdio::null()).kill_on_drop(true).output().await?)?;
    }
    Ok(())
}
