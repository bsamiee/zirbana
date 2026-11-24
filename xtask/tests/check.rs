//! `check` over a tree `write` produced, with no Git folder: a fresh tree passes beside hand-written files and each file an ignore file of the
//! tree names, an ignore file it cannot read fails it and one above the tree names nothing, every stale or orphaned file of the description,
//! TypeScript, or Python fails naming itself once until `write` runs again, a manifest apart from the workspace's version, or no manifest with
//! a version, fails naming that manifest, and a file it cannot read fails by its I/O error.

use std::collections::BinaryHeap;
use std::io;
use std::path::{Path, PathBuf};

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

/// A change to one file of a tree: these bytes, its removal, its removal with the folder holding it, or a link to no file in its place.
#[derive(Debug, Clone, Copy)]
enum Edit {
    Bytes(&'static [u8]),
    Removed,
    FolderRemoved,
    Dangling,
}

/// A tree at `repository` in a folder removed when dropped, holding each package manifest at the workspace's version and every file `write`
/// writes, then changed by these edits, where a path that leaves the tree reaches the folder around it.
fn written(edits: &[(&str, Edit)]) -> Result<(TempDir, PathBuf), XtaskError> {
    let folder = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let root = folder.path().join("repository");
    [MANIFEST, WORKER].into_iter().try_for_each(|manifest| {
        fs_err::create_dir_all(root.join(manifest).with_file_name(""))?;
        fs_err::write(root.join(manifest), format!("{{ \"name\": \"zirbana\", \"version\": \"{WORKSPACE}\" }}\n"))
    })?;
    xtask::run(Command::Write, &root)?;
    edits.iter().try_for_each(|(path, edit)| {
        let path = root.join(path);
        match edit {
            Edit::Bytes(bytes) => fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::write(path, bytes)),
            Edit::Removed => fs_err::remove_file(path),
            Edit::FolderRemoved => fs_err::remove_dir_all(path.with_file_name("")),
            Edit::Dangling => fs_err::os::unix::fs::symlink("nowhere", path),
        }
    })?;
    Ok((folder, root))
}

/// What `check` refuses: the exit status, and what `subject` reads of the refusal, or the text of one it reads nothing of.
fn refused<T>(root: &Path, subject: impl FnOnce(&XtaskError) -> Option<T>) -> Result<(), (ExitCode, Result<T, String>)> {
    xtask::run(Command::Check, root).map_err(|error| {
        let detail = subject(&error).ok_or_else(|| error.to_string());
        (ExitCode::from(error), detail)
    })
}

/// The stale files a refusal names, sorted, each as often as it names it.
fn stale(error: &XtaskError) -> Option<Vec<PathBuf>> { if let XtaskError::Stale { paths } = error { Some(paths.iter().cloned().collect::<BinaryHeap<_>>().into_sorted_vec()) } else { None } }

#[rstest]
#[case::fresh(&[], Ok(()))]
#[case::beside_hand_written_files(
    &[
        ("packages/javascript/zirbana/src/kernel.ts", Edit::Bytes(b"export const kernel = 1;\n")),
        ("packages/python/zirbana/python/zirbana/_kernel.py", Edit::Bytes(b"kernel = 1\n")),
    ],
    Ok(())
)]
#[case::cache_an_ignore_file_names(
    &[
        (".gitignore", Edit::Bytes(b"__pycache__/\n")),
        ("packages/python/zirbana/python/zirbana/_generated/__pycache__/__init__.cpython-315.pyc", Edit::Bytes(b"cached")),
    ],
    Ok(())
)]
#[case::orphan_an_ignore_file_above_the_tree_names(
    &[("../.gitignore", Edit::Bytes(b"gone.ts\n")), ("packages/javascript/zirbana/src/generated/gone.ts", Edit::Bytes(b"export const gone = {};\n"))],
    Err((ExitCode::DataErr, Ok(vec![PathBuf::from("packages/javascript/zirbana/src/generated/gone.ts")])))
)]
#[case::malformed_ignore_file(
    &[("packages/javascript/zirbana/src/generated/sub/.gitignore", Edit::Bytes(b"a[z-a]\n"))],
    Err((ExitCode::Software, Err("could not walk the generated files".to_owned())))
)]
fn tree_write_produced_passes_check_beside_hand_written_files_and_what_its_own_ignore_files_name(
    #[case] edits: &[(&str, Edit)],
    #[case] verdict: Result<(), (ExitCode, Result<Vec<PathBuf>, String>)>,
) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    assert_eq!(refused(&root, stale), verdict, "every file as `write` left it and the workspace's version, beside: {edits:?}");
    Ok(())
}

#[rstest]
#[case::description_edited(&[(DESCRIPTION, Edit::Bytes(b"{}\n"))])]
#[case::description_missing(&[(DESCRIPTION, Edit::Removed)])]
#[case::builders_edited(&[(BUILDERS, Edit::Bytes(b"export function backend() {}\n"))])]
#[case::builders_missing(&[(BUILDERS, Edit::Removed)])]
#[case::builders_not_text(&[(BUILDERS, Edit::Bytes(b"\xff\xfe"))])]
#[case::both_edited(&[(DESCRIPTION, Edit::Bytes(b"{}\n")), (BUILDERS, Edit::Bytes(b"export function backend() {}\n"))])]
#[case::python_builders_edited(&[(PYTHON, Edit::Bytes(b"def backend(): ...\n"))])]
#[case::python_builders_missing(&[(PYTHON, Edit::Removed)])]
#[case::python_generated_folder_missing(&[(PYTHON, Edit::FolderRemoved)])]
#[case::orphans(&[
    ("packages/javascript/zirbana/src/generated/zirbana/gone.ts", Edit::Bytes(b"export const gone = {};\n")),
    ("packages/python/zirbana/python/zirbana/_generated/gone.py", Edit::Bytes(b"gone = 1\n")),
])]
#[case::hidden_orphan(&[("packages/javascript/zirbana/src/generated/.gone.ts", Edit::Bytes(b"export const gone = {};\n"))])]
#[case::orphan_link(&[("packages/python/zirbana/python/zirbana/_generated/gone.py", Edit::Dangling)])]
fn stale_files_fail_check_naming_each_until_write_runs_again(#[case] edits: &[(&str, Edit)]) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    let want = edits.iter().map(|(path, _)| PathBuf::from(path)).collect::<BinaryHeap<_>>().into_sorted_vec();
    assert_eq!(refused(&root, stale), Err((ExitCode::DataErr, Ok(want))), "each file changed after `write`, once each and no other: {edits:?}");
    xtask::run(Command::Write, &root)?;
    assert_eq!(refused(&root, stale), Ok(()), "`write` again rewrites each changed file and removes each orphan: {edits:?}");
    Ok(())
}

#[rstest]
#[case::package(MANIFEST, "9.9.9")]
#[case::worker(WORKER, "9.9.9")]
#[case::prerelease(MANIFEST, "WORKSPACE-rc.1")]
#[case::empty(MANIFEST, "")]
fn package_version_apart_from_the_workspace_fails_check(#[case] manifest: &str, #[case] version: &str) -> Result<(), XtaskError> {
    let ((_folder, root), version) = (written(&[])?, version.replace("WORKSPACE", WORKSPACE));
    fs_err::write(root.join(manifest), format!("{{ \"version\": \"{version}\" }}\n"))?;
    let found = refused(&root, |error| if let XtaskError::Version { path, found } = error { Some((path.clone(), found.clone())) } else { None });
    assert_eq!(found, Err((ExitCode::DataErr, Ok((PathBuf::from(manifest), version.clone())))), "`{manifest}` stating `{version}`");
    Ok(())
}

#[rstest]
#[case::empty(MANIFEST, "", ".")]
#[case::trailing(MANIFEST, "{ \"version\": \"WORKSPACE\" } {}\n", ".")]
#[case::no_version(MANIFEST, "{ \"name\": \"zirbana\" }\n", ".")]
#[case::version_no_text(MANIFEST, "{ \"version\": 1 }\n", "version")]
#[case::worker_no_version(WORKER, "{ \"name\": \"@zirbana/worker\" }\n", ".")]
fn manifest_with_no_version_alone_fails_check_naming_it_and_the_field(#[case] manifest: &str, #[case] text: &str, #[case] field: &str) -> Result<(), XtaskError> {
    let (_folder, root) = written(&[])?;
    fs_err::write(root.join(manifest), text.replace("WORKSPACE", WORKSPACE))?;
    let found = refused(&root, |error| if let XtaskError::Manifest { path, source } = error { Some((path.clone(), source.path().to_string())) } else { None });
    assert_eq!(found, Err((ExitCode::DataErr, Ok((PathBuf::from(manifest), field.to_owned())))), "`{manifest}` holding {text:?}");
    Ok(())
}

#[rstest]
#[case::manifest_missing(&[(MANIFEST, Edit::Removed)], ExitCode::NoInput, io::ErrorKind::NotFound)]
#[case::folder_in_place_of_the_description(&[(DESCRIPTION, Edit::Removed), ("zirbana.schema.json/inside", Edit::Bytes(b""))], ExitCode::IoErr, io::ErrorKind::IsADirectory)]
fn file_check_cannot_read_fails_it_by_its_io_error(#[case] edits: &[(&str, Edit)], #[case] status: ExitCode, #[case] kind: io::ErrorKind) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    let found = refused(&root, |error| if let XtaskError::Io(source) = error { Some(source.kind()) } else { None });
    assert_eq!(found, Err((status, Ok(kind))), "status and kind of the read that failed, beside: {edits:?}");
    Ok(())
}
