//! `check` over a tree `write` produced: a fresh tree passes, every stale or orphaned file of the description, TypeScript, or Python fails naming itself
//! until `write` runs again, and a manifest apart from the workspace's version, or no manifest with a version, fails naming that manifest.

use std::collections::BTreeSet;
use std::path::PathBuf;

use rstest::rstest;
use sysexits::ExitCode;
use tempfile::TempDir;
use xtask::{Command, XtaskError};

const WORKSPACE: &str = env!("CARGO_PKG_VERSION");
const MANIFEST: &str = "packages/javascript/zirbana/package.json";
const WORKER: &str = "packages/javascript/worker/package.json";
const DESCRIPTION: &str = "zirbana.schema.json";
const BUILDERS: &str = "packages/javascript/zirbana/src/generated/zirbana.ts";
const PYTHON: &str = "packages/python/zirbana/python/zirbana/_generated/__init__.py";

/// A tree removed when dropped, holding each package manifest at the workspace's version and every file `write` writes.
fn written() -> Result<TempDir, XtaskError> {
    let tree = tempfile::tempdir()?;
    [MANIFEST, WORKER].into_iter().try_for_each(|manifest| {
        fs_err::create_dir_all(tree.path().join(manifest).with_file_name(""))?;
        fs_err::write(tree.path().join(manifest), format!("{{ \"name\": \"zirbana\", \"version\": \"{WORKSPACE}\" }}\n"))
    })?;
    xtask::run(Command::Write, tree.path()).map(|()| tree)
}

/// What `check` refuses: the exit status and the stale files, or the text of any other refusal.
fn refused(tree: &TempDir) -> Result<(), (ExitCode, Result<BTreeSet<PathBuf>, String>)> {
    xtask::run(Command::Check, tree.path()).map_err(|error| {
        let detail = match &error {
            XtaskError::Stale { paths } => Ok(paths.iter().cloned().collect()),
            other => Err(other.to_string()),
        };
        (ExitCode::from(error), detail)
    })
}

#[test]
fn tree_write_produced_passes_check() -> Result<(), XtaskError> {
    let tree = written()?;
    assert_eq!(refused(&tree), Ok(()), "every file as `write` left it, and the workspace's version");
    Ok(())
}

#[test]
fn description_states_its_root_keywords_before_its_named_shapes() -> Result<(), XtaskError> {
    let tree = written()?;
    let text = fs_err::read_to_string(tree.path().join(DESCRIPTION))?;
    let at = |key: &str| text.find(&format!("\n  \"{key}\": "));
    assert_eq!([at("$schema"), at("title"), at("properties"), at("$defs")].map(|position| position.is_some()), [true; 4], "each root keyword at the first level of `{DESCRIPTION}`");
    assert!(at("$schema") < at("title") && at("title") < at("properties") && at("properties") < at("$defs"), "`$schema`, `title`, and `properties` before `$defs`");
    Ok(())
}

#[rstest]
#[case::description_edited(&[(DESCRIPTION, Some("{}\n"))])]
#[case::description_missing(&[(DESCRIPTION, None)])]
#[case::builders_edited(&[(BUILDERS, Some("export function backend() {}\n"))])]
#[case::builders_missing(&[(BUILDERS, None)])]
#[case::both_edited(&[(DESCRIPTION, Some("{}\n")), (BUILDERS, Some("export function backend() {}\n"))])]
#[case::python_builders_edited(&[(PYTHON, Some("def backend(): ...\n"))])]
#[case::python_builders_missing(&[(PYTHON, None)])]
#[case::orphans(&[
    ("packages/javascript/zirbana/src/generated/zirbana/gone.ts", Some("export const gone = {};\n")),
    ("packages/python/zirbana/python/zirbana/_generated/gone.py", Some("gone = 1\n")),
])]
fn stale_files_fail_check_naming_each_until_write_runs_again(#[case] edits: &[(&str, Option<&str>)]) -> Result<(), XtaskError> {
    let tree = written()?;
    edits.iter().try_for_each(|(path, text)| match text {
        Some(text) => fs_err::create_dir_all(tree.path().join(path).with_file_name("")).and_then(|()| fs_err::write(tree.path().join(path), text)),
        None => fs_err::remove_file(tree.path().join(path)),
    })?;
    assert_eq!(refused(&tree), Err((ExitCode::DataErr, Ok(edits.iter().map(|(path, _)| PathBuf::from(path)).collect()))), "each file changed after `write`, and no other: {edits:?}");
    xtask::run(Command::Write, tree.path())?;
    assert_eq!(refused(&tree), Ok(()), "`write` again rewrites each changed file and removes each orphan: {edits:?}");
    Ok(())
}

#[rstest]
#[case::package(MANIFEST, "9.9.9")]
#[case::worker(WORKER, "9.9.9")]
#[case::prerelease(MANIFEST, "WORKSPACE-rc.1")]
fn package_version_apart_from_the_workspace_fails_check(#[case] manifest: &str, #[case] version: &str) -> Result<(), XtaskError> {
    let (tree, version) = (written()?, version.replace("WORKSPACE", WORKSPACE));
    fs_err::write(tree.path().join(manifest), format!("{{ \"version\": \"{version}\" }}\n"))?;
    assert_eq!(refused(&tree), Err((ExitCode::DataErr, Err(XtaskError::Version { path: PathBuf::from(manifest), found: version.clone() }.to_string()))), "`{manifest}` stating `{version}`");
    Ok(())
}

#[rstest]
#[case::trailing("{ \"version\": \"WORKSPACE\" } {}\n", ".")]
#[case::no_version("{ \"name\": \"zirbana\" }\n", ".")]
#[case::version_no_text("{ \"version\": 1 }\n", "version")]
fn manifest_with_no_version_alone_fails_check_naming_it_and_the_field(#[case] text: &str, #[case] field: &str) -> Result<(), XtaskError> {
    let tree = written()?;
    fs_err::write(tree.path().join(MANIFEST), text.replace("WORKSPACE", WORKSPACE))?;
    let refused = xtask::run(Command::Check, tree.path()).map_err(|error| {
        let detail = match &error {
            XtaskError::Manifest { path, source } => Ok((path.clone(), source.path().to_string())),
            other => Err(other.to_string()),
        };
        (ExitCode::from(error), detail)
    });
    assert_eq!(refused, Err((ExitCode::DataErr, Ok((PathBuf::from(MANIFEST), field.to_owned())))), "`{MANIFEST}` holding {text:?}");
    Ok(())
}
