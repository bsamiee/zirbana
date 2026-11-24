//! `zirbana emit`, run as the built binary: the document a definition prints on stdout, and each failure told apart by exit status and stderr.

use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use rstest::{Context, rstest};
use serde_json::Value;
use sysexits::ExitCode;

const ENGINE: &str = env!("CARGO_PKG_VERSION");
const DOCUMENT: &str = r#"export default { schema: "<version>", backend: "tools" };"#;

/// Fresh directory of this test case's own holding these files, each `<version>` written as the engine's.
fn folder(context: &Context, files: &[(&str, &str)]) -> io::Result<PathBuf> {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("emit").join(context.name).join(context.description.unwrap_or_default());
    fs_err::remove_dir_all(&root).or_else(|error| (error.kind() == io::ErrorKind::NotFound).ok_or(error))?;
    fs_err::create_dir_all(&root)?;
    files.iter().try_for_each(|(file, text)| fs_err::write(root.join(file), text.replace("<version>", ENGINE)))?;
    Ok(root)
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Any JSON decodes into a `Value`, so its decode fails only at a line and column, with no field path to name")]
fn each_fixture_definition_prints_its_golden_document_alone() -> io::Result<()> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let cases = fs_err::read_dir(&fixtures)?.map(|entry| entry.and_then(|entry| entry.file_type().map(|kind| kind.is_dir().then(|| entry.path())))).collect::<io::Result<Vec<_>>>()?;
    let (got, want): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .flatten()
        .map(|case| {
            let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&case).output()?;
            let golden = serde_json::from_str::<Value>(&fs_err::read_to_string(case.join("document.json"))?.replace("<version>", ENGINE))?;
            let printed = serde_json::from_slice::<Value>(&output.stdout).map_err(|error| error.to_string());
            Ok(((case.clone(), ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), printed), (case, Ok(ExitCode::Ok), String::new(), Ok(golden))))
        })
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .unzip();
    assert!(!want.is_empty(), "a case folder under {}", fixtures.display());
    assert_eq!(got, want, "each case: its folder, the exit status, an empty stderr, and stdout as one JSON document and nothing after it");
    Ok(())
}

#[rstest]
fn definition_prints_its_document_alone_on_stdout_and_its_own_logs_and_warnings_on_stderr(#[context] context: Context) -> io::Result<()> {
    let definition = r#"console.log("loading parts"); process.emitWarning("unpinned parts"); export default { schema: "<version>", local: {}, backend: "tools" };"#;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(folder(&context, &[("package.json", "{}"), ("backend.ts", definition)])?).output()?;
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let written = stderr.lines().filter(|line| !line.starts_with("(Use `node --trace-warnings ")).collect::<Vec<_>>();
    assert_eq!(
        (ExitCode::try_from(output.status), stdout),
        (Ok(ExitCode::Ok), format!(r#"{{"schema":"{ENGINE}","local":{{}},"backend":"tools"}}"#).into()),
        "status, and stdout in the key order `JSON.stringify` wrote, which neither sorted keys nor the fields of `Document` follow"
    );
    assert!(matches!(written.as_slice(), ["loading parts", warning] if warning.ends_with(") Warning: unpinned parts")), "the definition's own log and warning, and no other line: {stderr}");
    Ok(())
}

#[rstest]
#[case::without_definition(&[], ExitCode::NoInput, "`backend.ts`")]
#[case::failing_definition(&[("backend.ts", r#"throw new Error("definition broke: no machines");"#)], ExitCode::Config, "definition broke: no machines")]
#[case::failing_after_its_document(&[("backend.ts", r#"export default { schema: "<version>", backend: "tools" }; process.exitCode = 3;"#)], ExitCode::Config, "exit status: 3")]
#[case::killed_by_a_signal(&[("backend.ts", r#"process.kill(process.pid, "SIGKILL");"#)], ExitCode::Config, "signal")]
#[case::without_default_export(&[("backend.ts", r#"export const backend = { schema: "<version>", backend: "tools" };"#)], ExitCode::Config, "default export")]
#[case::empty_under_a_typeless_package(&[("package.json", "{}"), ("backend.ts", "")], ExitCode::Config, "default export")]
#[case::logged_without_default_export(&[("backend.ts", r#"console.log('{"schema":"<version>","backend":"tools"}'); export const backend = 1;"#)], ExitCode::Config, "default export")]
#[case::default_export_json_cannot_hold(&[("backend.ts", "export default () => {};")], ExitCode::Config, "default export")]
#[case::refused_document(&[("backend.ts", r#"export default { schema: "<version>", backend: "Tools" };"#)], ExitCode::DataErr, "backend: `Tools`")]
fn definition_at_fault_exits_its_status_and_names_the_fault(#[context] context: Context, #[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] named: &str) -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(folder(&context, files)?).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains(named), "stderr names {named}: {stderr}");
    Ok(())
}

#[rstest]
#[case::unreadable(|file: &Path| fs_err::write(file, DOCUMENT).and_then(|()| fs_err::set_permissions(file, Permissions::from_mode(0o000))), ExitCode::NoPerm)]
#[case::directory(|file: &Path| fs_err::create_dir(file), ExitCode::IoErr)]
fn definition_the_engine_cannot_read_exits_by_its_io_error(#[context] context: Context, #[case] made: fn(&Path) -> io::Result<()>, #[case] status: ExitCode) -> io::Result<()> {
    let root = folder(&context, &[])?;
    made(&root.join("backend.ts"))?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(root).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert!(stderr.contains("could not read the definition"), "stderr names the read that failed: {stderr}");
    Ok(())
}

#[rstest]
#[case::absent_from_path(&[])]
#[case::not_executable(&[("node", "#!/bin/sh\n")])]
fn node_that_cannot_start_exits_unavailable(#[context] context: Context, #[case] programs: &[(&str, &str)]) -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(folder(&context, &[programs, &[("backend.ts", DOCUMENT)]].concat())?).env("PATH", ".").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Unavailable), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("node"), "stderr names the program that did not start: {stderr}");
    Ok(())
}

#[rstest]
#[case::document(&["emit"])]
#[case::help(&["--help"])]
#[case::version(&["--version"])]
fn reader_that_closed_stdout_ends_output_as_success(#[context] context: Context, #[case] arguments: &[&str]) -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(arguments).current_dir(folder(&context, &[("backend.ts", DOCUMENT)])?).stdout(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr)), (Ok(ExitCode::Ok), "".into()), "status, and an empty stderr: {arguments:?}");
    Ok(())
}

#[rstest]
#[case::usage(&["frobnicate"], ExitCode::Usage)]
#[case::definition(&["emit"], ExitCode::NoInput)]
fn reader_that_closed_stderr_leaves_the_failure_its_status(#[context] context: Context, #[case] arguments: &[&str], #[case] status: ExitCode) -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(arguments).current_dir(folder(&context, &[])?).stderr(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {arguments:?}");
    Ok(())
}

#[rstest]
fn stdout_file_past_its_size_limit_exits_io_err(#[context] context: Context) -> io::Result<()> {
    let output = Command::new("sh")
        .args(["-c", r#"trap "" XFSZ; ulimit -f 0; exec "$0" emit > document.json"#, env!("CARGO_BIN_EXE_zirbana")])
        .current_dir(folder(&context, &[("backend.ts", DOCUMENT)])?)
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::IoErr), "status: {stderr}");
    assert!(stderr.contains("could not print the document: "), "stderr names the write that failed and its cause: {stderr}");
    Ok(())
}

#[rstest]
#[case::no_command(&[])]
#[case::unknown_command(&["frobnicate"])]
#[case::argument_past_a_command(&["emit", "extra"])]
fn arguments_outside_a_command_exit_usage_and_print_it_on_stderr(#[case] arguments: &[&str]) -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(arguments).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "status, and an empty stdout: {arguments:?}");
    assert!(stderr.contains("Usage: zirbana"), "stderr prints the usage: {stderr}");
    Ok(())
}

#[rstest]
#[case::help("--help", "emit")]
#[case::version("--version", ENGINE)]
fn help_and_version_print_on_stdout_and_exit_ok(#[case] flag: &str, #[case] named: &str) -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg(flag).output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr)), (Ok(ExitCode::Ok), "".into()), "status, and an empty stderr");
    assert!(stdout.contains(named), "stdout names {named}: {stdout}");
    Ok(())
}
