//! `check` over a tree `write` produced: a fresh tree passes, every stale file of the description, TypeScript, or Python fails naming itself,
//! and a package version apart from the workspace's fails naming the manifest.

use std::io;
use std::path::{Path, PathBuf};

use rstest::rstest;
use xtask::{Command, XtaskError};

const WORKSPACE: &str = env!("CARGO_PKG_VERSION");
const MANIFEST: &str = "packages/javascript/zirbana/package.json";
const DESCRIPTION: &str = "zirbana.schema.json";
const BUILDERS: &str = "packages/javascript/zirbana/src/generated/zirbana.ts";
const PYTHON: &str = "packages/python/zirbana/python/zirbana/_generated/__init__.py";

/// A tree of this case alone, emptied first, holding a package manifest at `version` and every file `write` writes.
fn written(case: &str, version: &str) -> Result<PathBuf, XtaskError> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("check").join(case);
    fs_err::remove_dir_all(&root).or_else(|source| (source.kind() == io::ErrorKind::NotFound).ok_or(source))?;
    fs_err::create_dir_all(root.join(MANIFEST).with_file_name(""))?;
    fs_err::write(root.join(MANIFEST), format!("{{ \"name\": \"zirbana\", \"version\": \"{version}\" }}\n"))?;
    xtask::run(Command::Write, &root).map(|()| root)
}

#[test]
fn tree_write_produced_passes_check() -> Result<(), XtaskError> {
    let root = written("fresh", WORKSPACE)?;
    assert_eq!(xtask::run(Command::Check, &root).map_err(|error| error.to_string()), Ok(()), "every file as `write` left it, and the workspace's version");
    Ok(())
}

#[rstest]
#[case::description_edited("description-edited", &[(DESCRIPTION, Some("{}\n"))])]
#[case::builders_edited("builders-edited", &[(BUILDERS, Some("export function backend() {}\n"))])]
#[case::builders_missing("builders-missing", &[(BUILDERS, None)])]
#[case::both_edited("both-edited", &[(DESCRIPTION, Some("{}\n")), (BUILDERS, Some("export function backend() {}\n"))])]
#[case::python_builders_edited("python-builders-edited", &[(PYTHON, Some("def backend(): ...\n"))])]
#[case::python_builders_missing("python-builders-missing", &[(PYTHON, None)])]
fn stale_files_fail_check_naming_each(#[case] case: &str, #[case] edits: &[(&str, Option<&str>)]) -> Result<(), XtaskError> {
    let root = written(case, WORKSPACE)?;
    edits.iter().try_for_each(|(path, text)| match text {
        Some(text) => fs_err::write(root.join(path), text),
        None => fs_err::remove_file(root.join(path)),
    })?;
    let refused = xtask::run(Command::Check, &root).map_err(|error| match error {
        XtaskError::Stale { paths } => Ok(paths.into_iter().collect::<Vec<_>>()),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok(edits.iter().map(|(path, _)| PathBuf::from(path)).collect())), "each file changed after `write`, and no other: {edits:?}");
    Ok(())
}

#[test]
fn package_version_apart_from_the_workspace_fails_check() -> Result<(), XtaskError> {
    let root = written("version", "9.9.9")?;
    let refused = xtask::run(Command::Check, &root).map_err(|error| match error {
        XtaskError::Version { path, found } => Ok((path, found)),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok((PathBuf::from(MANIFEST), "9.9.9".to_owned()))), "the manifest, and the version it states");
    Ok(())
}
