//! `write` and `check` over a tree with no Git folder, and the built binary: `write` writes the description schemars derives from the document and
//! each package's root builder, and keeps each file an ignore file of the tree names, a fresh tree passes `check` beside hand-written files and
//! each such file, a file an ignore file above the tree names is an orphan, every stale or orphaned file of the description, TypeScript, or
//! Python fails naming itself once until `write` runs again, and `check` leaves each as it found it, a manifest apart from the workspace's
//! version, or no manifest with a version, fails naming that manifest, an ignore file it cannot read or a folder it cannot list fails naming
//! where the walk stopped, and a file it cannot read fails by its I/O error. The binary answers help on stdout and a word it does not know on
//! stderr, each through a reader that closed its end.

use core::assert_matches;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::{io, process};

use ignore::WalkBuilder;
use rstest::rstest;
use sysexits::ExitCode;
use tempfile::TempDir;
use xtask::{Command, XtaskError};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const MANIFEST: &str = "packages/javascript/zirbana/package.json";
const DESCRIPTION: &str = "zirbana.schema.json";
const BUILDERS: &str = "packages/javascript/zirbana/src/generated/zirbana.ts";
const PYTHON: &str = "packages/python/zirbana/python/zirbana/_generated/__init__.py";

/// A change to one file of a tree: these bytes, its removal, a link to no file in its place, or the folder holding it made empty and unreadable.
#[derive(Debug, Clone, Copy)]
enum Edit {
    Bytes(&'static [u8]),
    Removed,
    Dangling,
    Locked,
}

/// A tree at `repository` in a folder removed when dropped, holding the package manifest at the workspace's version and every file `write`
/// writes, then changed by these edits, where a path that leaves the tree reaches the folder around it.
fn written(edits: &[(&str, Edit)]) -> Result<(TempDir, PathBuf), XtaskError> {
    let folder = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let root = folder.path().join("repository");
    fs_err::create_dir_all(root.join(MANIFEST).with_file_name(""))?;
    fs_err::write(root.join(MANIFEST), format!("{{ \"name\": \"zirbana\", \"version\": \"{VERSION}\" }}\n"))?;
    xtask::run(Command::Write, &root)?;
    edits.iter().try_for_each(|(path, edit)| {
        let path = root.join(path);
        match edit {
            Edit::Bytes(bytes) => fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::write(path, bytes)),
            Edit::Removed => fs_err::remove_file(path),
            Edit::Dangling => fs_err::os::unix::fs::symlink("nowhere", path),
            Edit::Locked => fs_err::create_dir_all(path.with_file_name("")).and_then(|()| fs_err::set_permissions(path.with_file_name(""), Permissions::from_mode(0o000))),
        }
    })?;
    Ok((folder, root))
}

#[test]
fn write_writes_the_description_schemars_derives_from_the_document_and_the_root_builder_of_each_package() -> Result<(), Box<dyn core::error::Error>> {
    let (_folder, root) = written(&[])?;
    let schema = fs_err::read_to_string(root.join(DESCRIPTION))?;
    // A change to the description is a visible change in review (ARCHITECTURE.md section 04.1): one key to a line, ending in a line break.
    assert_eq!(
        (schema.lines().take(2).collect::<Vec<_>>(), schema.ends_with("}\n")),
        (vec!["{", "  \"$schema\": \"https://json-schema.org/draft/2020-12/schema\","], true),
        "`{DESCRIPTION}` opens one key to a line and ends in a line break"
    );
    let description = serde_path_to_error::deserialize::<_, serde_json::Value>(&mut serde_json::Deserializer::from_str(&schema))?;
    assert_eq!(description, serde_json::to_value(schemars::schema_for!(zirbana_document::Document))?, "`{DESCRIPTION}` decodes to the schema of `Document`");
    let builders = [(BUILDERS, "export function backend("), (PYTHON, "def backend(")].map(|(file, builder)| fs_err::read_to_string(root.join(file)).map(|text| text.contains(builder)));
    assert_eq!(builders.into_iter().collect::<io::Result<Vec<_>>>()?, [true, true], "`{BUILDERS}` and `{PYTHON}` each define the builder `backend`");
    Ok(())
}

#[rstest]
#[case::fresh(&[])]
#[case::beside_hand_written_files(&[
    ("packages/javascript/zirbana/src/kernel.ts", Edit::Bytes(b"export const kernel = 1;\n")),
    ("packages/python/zirbana/python/zirbana/_kernel.py", Edit::Bytes(b"kernel = 1\n")),
])]
fn tree_write_produced_passes_check_beside_hand_written_files(#[case] edits: &[(&str, Edit)]) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    assert_matches!(xtask::run(Command::Check, &root), Ok(()), "every file as `write` left it and the workspace's version, beside: {edits:?}");
    Ok(())
}

#[test]
fn orphan_an_ignore_file_above_the_tree_names_fails_check_until_write_removes_it() -> Result<(), XtaskError> {
    const GONE: &str = "packages/javascript/zirbana/src/generated/gone.ts";
    let (_folder, root) = written(&[("../.gitignore", Edit::Bytes(b"gone.ts\n")), (GONE, Edit::Bytes(b"export const gone = {};\n"))])?;
    assert_matches!(xtask::run(Command::Check, &root), Err(XtaskError::Stale { paths }) if paths.iter().eq([Path::new(GONE)]), "the orphan alone, whatever the ignore file above the tree says");
    xtask::run(Command::Write, &root)?;
    assert_matches!(xtask::run(Command::Check, &root), Ok(()), "`write` removes the orphan");
    Ok(())
}

#[rstest]
#[case::git_ignore(".gitignore")]
#[case::ignore(".ignore")]
fn file_an_ignore_file_of_the_tree_names_stays_through_write_and_passes_check(#[case] ignore: &str) -> Result<(), XtaskError> {
    const CACHE: &str = "packages/python/zirbana/python/zirbana/_generated/__pycache__/__init__.cpython-315.pyc";
    let (_folder, root) = written(&[(ignore, Edit::Bytes(b"__pycache__/\n")), (CACHE, Edit::Bytes(b"cached"))])?;
    xtask::run(Command::Write, &root)?;
    assert_matches!((fs_err::read(root.join(CACHE))?.as_slice(), xtask::run(Command::Check, &root)), (b"cached", Ok(())), "the cache `{ignore}` names, as it was, after `write` and through `check`");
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
#[case::orphans(&[
    ("packages/javascript/zirbana/src/generated/zirbana/gone.ts", Edit::Bytes(b"export const gone = {};\n")),
    ("packages/python/zirbana/python/zirbana/_generated/gone.py", Edit::Bytes(b"gone = 1\n")),
])]
#[case::hidden_orphan(&[("packages/javascript/zirbana/src/generated/.gone.ts", Edit::Bytes(b"export const gone = {};\n"))])]
#[case::orphan_link(&[("packages/python/zirbana/python/zirbana/_generated/gone.py", Edit::Dangling)])]
fn stale_files_fail_check_naming_each_until_write_runs_again(#[case] edits: &[(&str, Edit)]) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    let held = || edits.iter().map(|(path, _)| (fs_err::read(root.join(path)).map_err(|error| error.kind()), fs_err::read_link(root.join(path)).map_err(|error| error.kind()))).collect::<Vec<_>>();
    let (before, mut want) = (held(), edits.iter().map(|(path, _)| Path::new(path)).collect::<Vec<_>>());
    want.sort_unstable();
    assert_matches!(
        xtask::run(Command::Check, &root),
        Err(XtaskError::Stale { paths }) if { let mut named = paths.iter().map(PathBuf::as_path).collect::<Vec<_>>(); named.sort_unstable(); named == want },
        "each file changed after `write`, once each and no other: {edits:?}"
    );
    assert_eq!(held(), before, "`check` leaves each changed file as it found it: {edits:?}");
    xtask::run(Command::Write, &root)?;
    assert_matches!(xtask::run(Command::Check, &root), Ok(()), "`write` again rewrites each changed file and removes each orphan: {edits:?}");
    Ok(())
}

#[test]
fn generated_folder_removed_fails_check_naming_each_file_write_put_there_until_write_runs_again() -> Result<(), XtaskError> {
    let (_folder, root) = written(&[])?;
    let folder = root.join(PYTHON).with_file_name("");
    let walked = WalkBuilder::new(&folder).standard_filters(false).build().collect::<Result<Vec<_>, _>>()?;
    let mut want = walked.iter().filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file())).filter_map(|entry| entry.path().strip_prefix(&root).ok()).collect::<Vec<_>>();
    want.sort_unstable();
    assert!(!want.is_empty(), "setup: `write` put a file under {}", folder.display());
    fs_err::remove_dir_all(&folder)?;
    assert_matches!(
        xtask::run(Command::Check, &root),
        Err(XtaskError::Stale { paths }) if { let mut named = paths.iter().map(PathBuf::as_path).collect::<Vec<_>>(); named.sort_unstable(); named == want },
        "each file `write` put under the removed folder, once each and no other"
    );
    assert!(!fs_err::exists(&folder)?, "`check` leaves the removed folder absent");
    xtask::run(Command::Write, &root)?;
    assert_matches!(xtask::run(Command::Check, &root), Ok(()), "`write` again writes the folder whole");
    Ok(())
}

#[rstest]
#[case::package("9.9.9")]
#[case::prerelease(format!("{VERSION}-rc.1"))]
#[case::surrounding_space(format!(" {VERSION} "))]
#[case::empty("")]
fn package_version_apart_from_the_workspace_fails_check_naming_its_manifest(#[case] version: String) -> Result<(), XtaskError> {
    let (_folder, root) = written(&[])?;
    fs_err::write(root.join(MANIFEST), format!("{{ \"version\": \"{version}\" }}\n"))?;
    let checked = xtask::run(Command::Check, &root);
    assert_matches!(&checked, Err(XtaskError::Version { path, found }) if path == Path::new(MANIFEST) && *found == version, "`{MANIFEST}` stating `{version}`, named in the refusal");
    assert_eq!(checked.map_err(ExitCode::from), Err(ExitCode::DataErr), "status of the refusal of `{MANIFEST}`");
    Ok(())
}

#[rstest]
#[case::empty("", &[])]
#[case::trailing(format!("{{ \"version\": \"{VERSION}\" }} {{}}\n"), &[])]
#[case::no_version("{ \"name\": \"zirbana\" }\n", &[])]
#[case::version_no_text("{ \"version\": 1 }\n", &["version"])]
// Serde's derive reads a record from a list too, which every record of the engine refuses (`docs/STANDARD.md` section 03, row [02]).
#[case::list_of_the_version(format!("[\"{VERSION}\"]\n"), &[])]
fn manifest_with_no_version_alone_fails_check_naming_it_and_the_field(#[case] text: String, #[case] field: &[&str]) -> Result<(), XtaskError> {
    let (_folder, root) = written(&[])?;
    fs_err::write(root.join(MANIFEST), &text)?;
    let checked = xtask::run(Command::Check, &root);
    assert_matches!(
        &checked,
        Err(XtaskError::Manifest { path, source }) if path == Path::new(MANIFEST) && source.path().iter().map(ToString::to_string).eq(field.iter().copied()),
        "`{MANIFEST}` holding {text:?}, at {field:?}, named in the refusal"
    );
    assert_eq!(checked.map_err(ExitCode::from), Err(ExitCode::DataErr), "status of the refusal of `{MANIFEST}`");
    Ok(())
}

#[rstest]
#[case::malformed_ignore_file(
    "packages/javascript/zirbana/src/generated/sub/.gitignore",
    Edit::Bytes(b"a[z-a]\n"),
    ExitCode::Software,
    None,
    ("generated/sub/.gitignore", Some("a[z-a]"))
)]
#[case::folder_it_cannot_list(
    "packages/javascript/zirbana/src/generated/locked/gone.ts",
    Edit::Locked,
    ExitCode::NoPerm,
    Some(io::ErrorKind::PermissionDenied),
    ("generated/locked", None)
)]
fn walk_check_cannot_finish_fails_naming_where_it_stopped(
    #[case] path: &str,
    #[case] edit: Edit,
    #[case] status: ExitCode,
    #[case] kind: Option<io::ErrorKind>,
    #[case] named: (&str, Option<&str>),
) -> Result<(), XtaskError> {
    /// The path and the glob of each place in `error` the walk stopped at.
    fn stopped(error: &ignore::Error) -> Vec<(Option<&Path>, Option<&str>)> {
        match error {
            ignore::Error::Partial(errors) => errors.iter().flat_map(stopped).collect(),
            ignore::Error::WithLineNumber { line: _, err } | ignore::Error::WithDepth { depth: _, err } => stopped(err),
            ignore::Error::WithPath { path, err } => stopped(err).into_iter().map(|(_, glob)| (Some(path.as_path()), glob)).collect(),
            ignore::Error::Glob { glob, err: _ } => vec![(None, glob.as_deref())],
            ignore::Error::Io(_) => vec![(None, None)],
            ignore::Error::Loop { ancestor: _, child: _ } | ignore::Error::UnrecognizedFileType(_) | ignore::Error::InvalidDefinition => Vec::new(),
        }
    }
    let (_folder, root) = written(&[(path, edit)])?;
    let checked = xtask::run(Command::Check, &root);
    fs_err::set_permissions(root.join(path).with_file_name(""), Permissions::from_mode(0o755))?;
    assert_matches!(
        &checked,
        Err(XtaskError::Walk(source)) if source.io_error().map(io::Error::kind) == kind
            && stopped(source).iter().any(|(at, glob)| at.is_some_and(|at| at.ends_with(named.0)) && *glob == named.1),
        "the I/O error under the walk's, and the path and the glob {named:?} it stopped at"
    );
    assert_eq!(checked.map_err(ExitCode::from), Err(status), "status of the walk that stopped");
    Ok(())
}

#[rstest]
#[case::manifest_missing(&[(MANIFEST, Edit::Removed)], ExitCode::NoInput, io::ErrorKind::NotFound)]
#[case::folder_in_place_of_the_description(&[(DESCRIPTION, Edit::Removed), ("zirbana.schema.json/inside", Edit::Bytes(b""))], ExitCode::IoErr, io::ErrorKind::IsADirectory)]
fn file_check_cannot_read_fails_it_by_its_io_error(#[case] edits: &[(&str, Edit)], #[case] status: ExitCode, #[case] kind: io::ErrorKind) -> Result<(), XtaskError> {
    let (_folder, root) = written(edits)?;
    let checked = xtask::run(Command::Check, &root);
    assert_matches!(&checked, Err(XtaskError::Io(source)) if source.kind() == kind, "kind of the read that failed, beside: {edits:?}");
    assert_eq!(checked.map_err(ExitCode::from), Err(status), "status of the read that failed, beside: {edits:?}");
    Ok(())
}

#[test]
fn binary_answers_help_on_stdout_naming_each_command() -> io::Result<()> {
    let output = process::Command::new(env!("CARGO_BIN_EXE_xtask")).arg("--help").output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!((ExitCode::try_from(output.status), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice()), "status, and an empty stderr");
    assert_eq!(
        ["write", "check"].into_iter().filter(|command| stdout.lines().any(|line| line.trim_start().starts_with(command))).collect::<Vec<_>>(),
        ["write", "check"],
        "a line of stdout opens with each command: {stdout}"
    );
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
    assert_eq!((ExitCode::try_from(output.status), output.stderr.as_slice()), (Ok(ExitCode::Ok), b"".as_slice()), "status, and an empty stderr");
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
