//! `zirbana emit`, run as the built binary: the document a definition prints on stdout, and each failure told apart by exit status and stderr.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::string::FromUtf8Error;

use rstest::rstest;
use serde_json::{Deserializer, Value};
use sysexits::ExitCode;

const ENGINE: &str = env!("CARGO_PKG_VERSION");
const BINARY: &str = env!("CARGO_BIN_EXE_zirbana");

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Json(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Trailing(#[from] serde_json::Error),
    #[error(transparent)]
    Text(#[from] FromUtf8Error),
}

/// One JSON value and nothing after it, as a reader of stdout takes it.
fn json(text: &[u8]) -> Result<Value, Failure> {
    let mut input = Deserializer::from_slice(text);
    let value = serde_path_to_error::deserialize(&mut input)?;
    input.end().map(|()| value).map_err(Failure::from)
}

/// A directory of this test's own under Cargo's temporary folder for integration tests.
fn directory(case: &str) -> io::Result<PathBuf> {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("emit").join(case);
    fs_err::create_dir_all(&directory).map(|()| directory)
}

#[test]
fn each_fixture_definition_prints_its_golden_document_alone() -> Result<(), Failure> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let cases = fs_err::read_dir(&fixtures)?.map(|entry| entry.and_then(|entry| entry.file_type().map(|kind| kind.is_dir().then(|| entry.path())))).collect::<io::Result<Vec<_>>>()?;
    let (got, want): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .flatten()
        .map(|case| {
            let output = Command::new(BINARY).arg("emit").current_dir(&case).output()?;
            let expected = json(fs_err::read_to_string(case.join("document.json"))?.replace("<version>", ENGINE).as_bytes())?;
            let name = case.file_name().map(OsStr::to_owned);
            Ok(((name.clone(), ExitCode::try_from(output.status), json(&output.stdout).map_err(|error| error.to_string())), (name, Ok(ExitCode::Ok), Ok(expected))))
        })
        .collect::<Result<Vec<_>, Failure>>()?
        .into_iter()
        .unzip();
    assert!(!want.is_empty(), "a case folder under {}", fixtures.display());
    assert_eq!(got, want, "each case: its folder, the exit status, and stdout as one JSON document");
    Ok(())
}

#[test]
fn directory_without_definition_exits_no_input() -> Result<(), Failure> {
    let output = Command::new(BINARY).arg("emit").current_dir(directory("without-definition")?).output()?;
    let stderr = String::from_utf8(output.stderr)?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::NoInput), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("backend.ts"), "stderr names the definition it looked for: {stderr}");
    Ok(())
}

#[rstest]
#[case::absent_from_path("node-absent", &[])]
#[case::not_executable("node-not-executable", &["node"])]
fn node_that_cannot_start_exits_unavailable(#[case] case: &str, #[case] files: &[&str]) -> Result<(), Failure> {
    let root = directory(case)?;
    fs_err::write(root.join("backend.ts"), format!(r#"export default {{ schema: "{ENGINE}", backend: "tools" }};"#))?;
    files.iter().try_for_each(|file| fs_err::write(root.join(file), "#!/bin/sh\n"))?;
    let output = Command::new(BINARY).arg("emit").current_dir(&root).env("PATH", &root).output()?;
    let stderr = String::from_utf8(output.stderr)?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Unavailable), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("node"), "stderr names the program that did not start: {stderr}");
    Ok(())
}

#[test]
fn failing_definition_exits_config_and_passes_its_own_report() -> Result<(), Failure> {
    let root = directory("failing-definition")?;
    fs_err::write(root.join("backend.ts"), r#"throw new Error("definition broke: no machines");"#)?;
    let output = Command::new(BINARY).arg("emit").current_dir(&root).output()?;
    let stderr = String::from_utf8(output.stderr)?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Config), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("definition broke: no machines"), "stderr holds what the definition reported: {stderr}");
    Ok(())
}

#[test]
fn refused_document_exits_data_err_naming_its_field() -> Result<(), Failure> {
    let root = directory("refused-document")?;
    fs_err::write(root.join("backend.ts"), format!(r#"export default {{ schema: "{ENGINE}", backend: "Tools" }};"#))?;
    let output = Command::new(BINARY).arg("emit").current_dir(&root).output()?;
    let stderr = String::from_utf8(output.stderr)?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::DataErr), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("backend: `Tools`"), "stderr names the field at fault, then the value it refused: {stderr}");
    Ok(())
}

#[rstest]
#[case::no_command(&[])]
#[case::unknown_command(&["frobnicate"])]
fn arguments_outside_a_command_exit_usage(#[case] arguments: &[&str]) -> io::Result<()> {
    let output = Command::new(BINARY).args(arguments).current_dir(directory("arguments")?).output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Usage), "arguments: {arguments:?}");
    Ok(())
}

#[test]
fn help_lists_emit_on_stdout_and_exits_ok() -> Result<(), Failure> {
    let output = Command::new(BINARY).arg("--help").current_dir(directory("arguments")?).output()?;
    let stdout = String::from_utf8(output.stdout)?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "help is no failure");
    assert!(stdout.contains("emit"), "help names the command: {stdout}");
    Ok(())
}
