//! `write` and `check` over a tree with no Git folder, and the built binary: `write` writes the description schemars derives from the document and
//! each package's root builder, and keeps each file an ignore file of the tree names, a fresh tree passes `check` beside hand-written files and
//! each such file, where one an ignore file above the tree names is an orphan, every stale or orphaned file of the description, TypeScript, or
//! Python fails naming itself once until `write` runs again, and `check` leaves each as it found it, a manifest apart from the workspace's
//! version, or no manifest with a version, fails naming that manifest, an ignore file it cannot read or a folder it cannot list fails naming
//! where the walk stopped, and a file it cannot read fails by its I/O error. The binary answers help on stdout and a word it does not know on
//! stderr, each through a reader that closed its end.

use std::collections::BinaryHeap;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::{io, process};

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

/// A change to one file of a tree: these bytes, its removal, its removal with the folder holding it, a link to no file in its place, or the
/// folder holding it made empty and unreadable.
#[derive(Debug, Clone, Copy)]
enum Edit {
    Bytes(&'static [u8]),
    Removed,
    FolderRemoved,
    Dangling,
    Locked,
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
            Edit::Locked => fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::set_permissions(path.with_file_name(""), Permissions::from_mode(0o000))),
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

#[test]
fn write_writes_the_description_schemars_derives_from_the_document_and_the_root_builder_of_each_package() -> Result<(), Box<dyn core::error::Error>> {
    let (_folder, root) = written(&[])?;
    let description = serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_slice(&fs_err::read(root.join(DESCRIPTION))?))?;
    assert_eq!(description, serde_json::to_value(schemars::schema_for!(zirbana_document::Document))?, "`{DESCRIPTION}` decodes to the schema of `Document`");
    let builders = [(BUILDERS, "export function backend("), (PYTHON, "def backend(")].map(|(file, builder)| fs_err::read_to_string(root.join(file)).map(|text| text.contains(builder)));
    assert_eq!(builders.into_iter().collect::<io::Result<Vec<_>>>()?, [true, true], "`{BUILDERS}` and `{PYTHON}` each define the builder `backend`");
    Ok(())
}

#[rstest]
#[case::fresh(&[], Ok(()))]
#[case::beside_hand_written_files(
    &[
        ("packages/javascript/zirbana/src/kernel.ts", Edit::Bytes(b"export const kernel = 1;\n")),
        ("packages/python/zirbana/python/zirbana/_kernel.py", Edit::Bytes(b"kernel = 1\n")),
    ],
    Ok(())
)]
#[case::orphan_an_ignore_file_above_the_tree_names(
    &[("../.gitignore", Edit::Bytes(b"gone.ts\n")), ("packages/javascript/zirbana/src/generated/gone.ts", Edit::Bytes(b"export const gone = {};\n"))],
    Err((ExitCode::DataErr, Ok(vec![PathBuf::from("packages/javascript/zirbana/src/generated/gone.ts")])))
)]
fn tree_write_produced_passes_check_beside_hand_written_files_and_not_beside_an_orphan_an_ignore_file_above_it_names(
    #[case] edits: &[(&str, Edit)],
    #[case] verdict: Result<(), (ExitCode, Result<Vec<PathBuf>, String>)>,
) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    assert_eq!(refused(&root, stale), verdict, "every file as `write` left it and the workspace's version, beside: {edits:?}");
    Ok(())
}

#[rstest]
#[case::git_ignore(".gitignore")]
#[case::ignore(".ignore")]
fn file_an_ignore_file_of_the_tree_names_stays_through_write_and_passes_check(#[case] ignore: &str) -> Result<(), XtaskError> {
    const CACHE: &str = "packages/python/zirbana/python/zirbana/_generated/__pycache__/__init__.cpython-315.pyc";
    let (_folder, root) = written(&[(ignore, Edit::Bytes(b"__pycache__/\n")), (CACHE, Edit::Bytes(b"cached"))])?;
    xtask::run(Command::Write, &root)?;
    assert_eq!((fs_err::read(root.join(CACHE))?, refused(&root, stale)), (b"cached".to_vec(), Ok(())), "the cache `{ignore}` names, as it was, after `write` and through `check`");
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
    let held = || edits.iter().map(|(path, _)| (fs_err::read(root.join(path)).map_err(|error| error.kind()), fs_err::read_link(root.join(path)).map_err(|error| error.kind()))).collect::<Vec<_>>();
    let (before, want) = (held(), edits.iter().map(|(path, _)| PathBuf::from(path)).collect::<BinaryHeap<_>>().into_sorted_vec());
    assert_eq!(refused(&root, stale), Err((ExitCode::DataErr, Ok(want))), "each file changed after `write`, once each and no other: {edits:?}");
    assert_eq!(held(), before, "`check` leaves each changed file as it found it: {edits:?}");
    xtask::run(Command::Write, &root)?;
    assert_eq!(refused(&root, stale), Ok(()), "`write` again rewrites each changed file and removes each orphan: {edits:?}");
    Ok(())
}

#[rstest]
#[case::package(MANIFEST, "9.9.9")]
#[case::worker(WORKER, "9.9.9")]
#[case::prerelease(MANIFEST, "WORKSPACE-rc.1")]
#[case::surrounding_space(MANIFEST, " WORKSPACE ")]
#[case::empty(MANIFEST, "")]
fn package_version_apart_from_the_workspace_fails_check_naming_its_manifest(#[case] manifest: &str, #[case] version: &str) -> Result<(), XtaskError> {
    let ((_folder, root), version) = (written(&[])?, version.replace("WORKSPACE", WORKSPACE));
    fs_err::write(root.join(manifest), format!("{{ \"version\": \"{version}\" }}\n"))?;
    let found = refused(&root, |error| if let XtaskError::Version { path, found } = error { Some((path.clone(), found.clone(), error.to_string().contains(manifest))) } else { None });
    assert_eq!(found, Err((ExitCode::DataErr, Ok((PathBuf::from(manifest), version.clone(), true)))), "`{manifest}` stating `{version}`, named in the refusal's text");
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
    let found = refused(&root, |error| if let XtaskError::Manifest { path, source } = error { Some((path.clone(), source.path().to_string(), error.to_string().contains(manifest))) } else { None });
    assert_eq!(found, Err((ExitCode::DataErr, Ok((PathBuf::from(manifest), field.to_owned(), true)))), "`{manifest}` holding {text:?}, named in the refusal's text");
    Ok(())
}

#[rstest]
#[case::malformed_ignore_file("packages/javascript/zirbana/src/generated/sub/.gitignore", Edit::Bytes(b"a[z-a]\n"), ExitCode::Software, None, &["generated/sub/.gitignore", "a[z-a]"])]
#[case::folder_it_cannot_list("packages/javascript/zirbana/src/generated/locked/gone.ts", Edit::Locked, ExitCode::NoPerm, Some(io::ErrorKind::PermissionDenied), &["generated/locked"])]
fn walk_check_cannot_finish_fails_naming_where_it_stopped(
    #[case] path: &str,
    #[case] edit: Edit,
    #[case] status: ExitCode,
    #[case] kind: Option<io::ErrorKind>,
    #[case] named: &[&str],
) -> Result<(), XtaskError> {
    let (_folder, root) = written(&[(path, edit)])?;
    let found = refused(&root, |error| if let XtaskError::Walk(source) = error { Some((source.io_error().map(io::Error::kind), source.to_string())) } else { None });
    fs_err::set_permissions(root.join(path).with_file_name(""), Permissions::from_mode(0o755))?;
    assert!(
        matches!(&found, Err((code, Ok((cause, text)))) if (*code, *cause) == (status, kind) && named.iter().all(|name| text.contains(name))),
        "status, the I/O error under the walk's, and each of {named:?} in its text: {found:?}"
    );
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

#[test]
fn binary_answers_help_on_stdout_naming_each_command() -> io::Result<()> {
    let output = process::Command::new(env!("CARGO_BIN_EXE_xtask")).arg("--help").output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!((ExitCode::try_from(output.status), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice()), "status, and an empty stderr");
    assert!(["write", "check"].iter().all(|command| stdout.contains(command)), "stdout names each command: {stdout}");
    Ok(())
}

#[test]
fn binary_answers_a_word_no_command_holds_on_stderr_naming_it() -> io::Result<()> {
    let output = process::Command::new(env!("CARGO_BIN_EXE_xtask")).arg("frobnicate").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("frobnicate"), "stderr names the word: {stderr}");
    Ok(())
}

#[test]
fn reader_that_closed_stdout_ends_help_as_success() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let output = process::Command::new(env!("CARGO_BIN_EXE_xtask")).arg("--help").stdout(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr)), (Ok(ExitCode::Ok), "".into()), "status, and an empty stderr");
    Ok(())
}

#[test]
fn reader_that_closed_stderr_ends_a_usage_error_by_its_io_error() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let output = process::Command::new(env!("CARGO_BIN_EXE_xtask")).arg("frobnicate").stderr(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::TempFail), b"".as_slice()), "status of a broken pipe, and an empty stdout");
    Ok(())
}
