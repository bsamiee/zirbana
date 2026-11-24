//! `check` over a tree `write` produced: a fresh tree passes, each stale file fails naming itself, and a package version apart from the workspace's fails naming the manifest.

use std::path::{Path, PathBuf};

use rstest::rstest;
use xtask::XtaskError;

const WORKSPACE: &str = env!("CARGO_PKG_VERSION");
const MANIFEST: &str = "packages/javascript/zirbana/package.json";

/// A tree of this test's own under Cargo's temporary folder, holding a package manifest at `version` and every file `write` writes.
fn written(case: &str, version: &str) -> Result<PathBuf, XtaskError> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("check").join(case);
    fs_err::create_dir_all(root.join(MANIFEST).with_file_name(""))?;
    fs_err::write(root.join(MANIFEST), format!("{{ \"name\": \"zirbana\", \"version\": \"{version}\" }}\n"))?;
    xtask::write(&root).map(|()| root)
}

#[test]
fn tree_write_produced_passes_check() -> Result<(), XtaskError> {
    let root = written("fresh", WORKSPACE)?;
    assert_eq!(xtask::check(&root).map_err(|error| error.to_string()), Ok(()), "every file as `write` left it, and the workspace's version");
    Ok(())
}

#[rstest]
#[case::description_edited("description-edited", "zirbana.schema.json", Some("{}\n"))]
#[case::builders_edited("builders-edited", "packages/javascript/zirbana/src/generated/zirbana.ts", Some("export function backend() {}\n"))]
#[case::builders_missing("builders-missing", "packages/javascript/zirbana/src/generated/zirbana.ts", None)]
fn stale_file_fails_check_naming_it_alone(#[case] case: &str, #[case] path: &str, #[case] text: Option<&str>) -> Result<(), XtaskError> {
    let root = written(case, WORKSPACE)?;
    match text {
        Some(text) => fs_err::write(root.join(path), text)?,
        None => fs_err::remove_file(root.join(path))?,
    }
    let refused = xtask::check(&root).map_err(|error| match error {
        XtaskError::Stale { paths } => Ok(paths),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok(vec![PathBuf::from(path)])), "the one file changed after `write`: {path}");
    Ok(())
}

#[test]
fn package_version_apart_from_the_workspace_fails_check() -> Result<(), XtaskError> {
    let root = written("version", "9.9.9")?;
    let refused = xtask::check(&root).map_err(|error| match error {
        XtaskError::Version { path, found } => Ok((path, found)),
        other => Err(other.to_string()),
    });
    assert_eq!(refused, Err(Ok((PathBuf::from(MANIFEST), "9.9.9".to_owned()))), "the manifest, and the version it states");
    Ok(())
}
