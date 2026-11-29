use core::{assert_matches, iter};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use rstest::rstest;
use sysexits::ExitCode;
use tempfile::TempDir;
use xtask::{Command, Drift, XtaskError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const MANIFEST: &str = "packages/javascript/zirbana/package.json";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn written() -> Result<(TempDir, PathBuf), XtaskError> {
    let folder = TempDir::new()?;
    let root = folder.path().join("repository");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/definitions");
    fs_err::create_dir_all(root.join(MANIFEST).with_file_name(""))?;
    fs_err::write(root.join(MANIFEST), format!("{{ \"name\": \"zirbana\", \"version\": \"{}\" }}\n", env!("CARGO_PKG_VERSION")))?;
    ["portfolio", "app"].iter().try_for_each(|case| {
        let document = Path::new("tests/fixtures/definitions").join(case).join("document.json");
        fs_err::create_dir_all(root.join(&document).with_file_name("")).and_then(|()| fs_err::copy(fixtures.join(case).join("document.json"), root.join(document)).map(drop))
    })?;
    xtask::run(Command::Write, &root)?;
    Ok((folder, root))
}

// --- [WRITE_AND_CHECK]

#[test]
fn tree_write_produced_passes_check_beside_hand_written_and_ignored_files() -> Result<(), XtaskError> {
    const KERNEL: &str = "packages/javascript/zirbana/src/kernel.ts";
    const CACHE: &str = "packages/python/zirbana/python/zirbana/_generated/__pycache__/__init__.cpython-315.pyc";
    let (_folder, root) = written()?;
    fs_err::write(root.join(KERNEL), "export const kernel = 1;\n")?;
    fs_err::write(root.join(".gitignore"), "__pycache__/\n")?;
    fs_err::create_dir_all(root.join(CACHE).with_file_name(""))?;
    fs_err::write(root.join(CACHE), "cached")?;
    xtask::run(Command::Write, &root)?;
    let kept = (fs_err::read(root.join(KERNEL))?, fs_err::read(root.join(CACHE))?);
    assert_matches!(
        (kept.0.as_slice(), kept.1.as_slice(), xtask::run(Command::Check, &root)),
        (b"export const kernel = 1;\n", b"cached", Ok(())),
        "a kernel beside the generated folder, and a cache `.gitignore` names inside it"
    );
    Ok(())
}

#[test]
fn check_names_every_drift_at_once_and_write_clears_each_stale_file() -> Result<(), XtaskError> {
    const DESCRIPTION: &str = "zirbana.schema.json";
    const PYTHON: &str = "packages/python/zirbana/python/zirbana/_generated/__init__.py";
    const RELEASED: &str = "packages/python/zirbana/python/zirbana/_generated/_version.py";
    const APP_FILE: &str = "tests/fixtures/resources/portfolio/portfolio/resources.ts";
    const ORPHAN: &str = "packages/javascript/zirbana/src/generated/gone.ts";
    let (folder, root) = written()?;
    fs_err::write(root.join(MANIFEST), "{ \"version\": \"9.9.9\" }\n")?;
    fs_err::write(root.join(DESCRIPTION), "{}\n")?;
    fs_err::remove_file(root.join(PYTHON))?;
    fs_err::write(root.join(RELEASED), "version = \"9.9.9\"\n")?;
    fs_err::write(root.join(APP_FILE), "export const resources = () => ({});\n")?;
    fs_err::write(root.join(ORPHAN), "export const gone = {};\n")?;
    fs_err::write(folder.path().join(".gitignore"), "gone.ts\n")?;
    let drifted = || match xtask::run(Command::Check, &root) {
        Ok(()) => Ok(BTreeSet::new()),
        Err(XtaskError::Drifted(drifts)) => Ok(drifts
            .into_iter()
            .map(|drift| match drift {
                Drift::Version { path, found } => (path, Some(found)),
                Drift::Stale { path } => (path, None),
            })
            .collect()),
        Err(refused @ (XtaskError::Io(_) | XtaskError::Walk(_) | XtaskError::Description(_) | XtaskError::Unwritten(_) | XtaskError::Manifest { path: _, source: _ } | XtaskError::Unbumped(_))) =>
            Err(refused),
    };
    let version = (PathBuf::from(MANIFEST), Some("9.9.9".to_owned()));
    let stale = [DESCRIPTION, PYTHON, RELEASED, APP_FILE, ORPHAN].map(|path| (PathBuf::from(path), None));
    let want = iter::chain([version.clone()], stale).collect::<BTreeSet<_>>();
    assert_eq!(drifted()?, want, "the version, the edited, removed, and orphaned files, and the app file of a fixture, whatever an ignore file above the tree names");
    assert_eq!(fs_err::read(root.join(DESCRIPTION))?, b"{}\n", "`check` leaves each file as it found it");
    xtask::run(Command::Write, &root)?;
    let released = fs_err::read_to_string(root.join(RELEASED))?;
    let stated = format!("version = \"{}\"", env!("CARGO_PKG_VERSION"));
    assert_eq!(released.lines().last(), Some(stated.as_str()), "`write` states the workspace version in the Python package's version module");
    assert_eq!(drifted()?, BTreeSet::from([version]), "`write` rewrites each stale file and removes the orphan, and the version stays for a person to set");
    Ok(())
}

// --- [ENTRY]

#[rstest]
#[case::no_subcommand(&["xtask"], (ExitCode::Usage, true, false))]
#[case::help(&["xtask", "--help"], (ExitCode::Ok, false, true))]
#[case::check_of_a_drifted_tree(&["xtask", "check"], (ExitCode::DataErr, true, false))]
fn entry_answers_each_call_on_its_stream_with_its_status(#[case] arguments: &[&str], #[case] want: (ExitCode, bool, bool)) -> Result<(), XtaskError> {
    let (_folder, root) = written()?;
    fs_err::write(root.join(MANIFEST), "{ \"version\": \"9.9.9\" }\n")?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let status = xtask::execute(arguments.iter().copied(), &root, &mut stdout, &mut stderr);
    let printed = (String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr));
    assert_eq!((status, stdout.is_empty(), stderr.is_empty()), want, "status, an empty stdout, an empty stderr, of {arguments:?}: {printed:?}");
    Ok(())
}

#[test]
fn help_into_a_closed_stdout_ends_as_success() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let mut stderr = Vec::new();
    let status = xtask::execute(["xtask", "--help"], Path::new("."), writer, &mut stderr);
    assert_eq!((status, stderr.as_slice()), (ExitCode::Ok, b"".as_slice()), "status, and an empty stderr");
    Ok(())
}
