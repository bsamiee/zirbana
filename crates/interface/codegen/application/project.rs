use std::path::{Path, PathBuf};
use std::process::Command;

use crate::error::CodegenError;

pub use crate::csharp::{csharp, namespace};
pub use crate::python::{PYPROJECT, Packages, packages};
pub const RUST_MODULE: &str = "backend";

pub fn typescript(folder: &Path, compiler_root: &Path) -> Result<PathBuf, CodegenError> {
    let project = |source| CodegenError::Project { project: folder.to_owned(), source };
    let compiler_root = std::path::absolute(compiler_root).map_err(project)?;
    let folder = std::path::absolute(folder).map_err(project)?;
    let names = std::fs::read_dir(&folder).map_err(project)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>().map_err(project)?;
    match &names.into_iter().filter(|name| {
        let name = Path::new(name);
        name.extension().is_some_and(|extension| extension == "json")
            && name.file_stem().is_some_and(|stem| stem == "tsconfig" || stem.as_encoded_bytes().starts_with(b"tsconfig."))
    }).collect::<Vec<_>>()[..] {
        [] => Ok(folder.join("zirbana/resources.ts")),
        configs => {
            let output = Command::new("node")
                .current_dir(&folder)
                .args(["--input-type=module", "-e", include_str!("typescript.mjs"), "--"])
                .arg(compiler_root)
                .args(configs)
                .output().map_err(project)?;
            match output.status.success() {
                true => serde_json::from_slice(&output.stdout).map_err(|error| project(std::io::Error::other(error))),
                false => Err(CodegenError::TypeScript { project: folder.to_owned(), diagnostic: String::from_utf8_lossy(&output.stderr).trim().to_owned() }),
            }
        }
    }
}
