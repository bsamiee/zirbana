//! `zirbana emit`, run as the built binary: the document a definition prints on stdout, and each failure told apart by exit status and stderr.

#![feature(deref_patterns, iterator_try_collect, try_blocks)]

use core::assert_matches;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use rstest::rstest;
use serde_json::Value;
use sysexits::ExitCode;
use tempfile::TempDir;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DOCUMENT: &str = r#"export default { schema: "<version>", backend: "tools" };"#;
const REFUSED: &str = r#"export default { schema: "<version>", backend: "Tools" };"#;
/// A document longer than the buffers of stdout and of a pipe, so its write reaches the reader before any flush and fills the pipe before Node
/// finishes, from a definition whose read of stdin leaves the pipe Node writes the document to non-blocking.
const LONG_DOCUMENT: &str =
    r#"process.stdin.isTTY; export default { schema: "<version>", backend: "tools", local: { daemons: [{ id: "daemon:exporter", command: ["exporter", "a".repeat(200000)] }] } };"#;
const FAILED: &str = "definition `backend.ts` failed: ";
const UNPRINTED: &str = "definition `backend.ts` printed no document: it has no default export";

/// Fresh directory holding these files, each `<version>` written as the engine's, removed when dropped.
fn folder(files: &[(&str, &str)]) -> io::Result<TempDir> {
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    files.iter().try_for_each(|(file, text)| fs_err::write(root.path().join(file), text.replace("<version>", VERSION)))?;
    Ok(root)
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Any JSON decodes into a `Value`, so its decode fails only at a line and column, with no field path to name")]
fn each_fixture_definition_prints_its_golden_document_alone() -> io::Result<()> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let cases = fs_err::read_dir(&fixtures)?.map(|entry| entry.and_then(|entry| entry.file_type().map(|kind| kind.is_dir().then(|| entry.path())))).try_collect::<Vec<_>>()?;
    let (got, want): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .flatten()
        .map(|case| -> io::Result<_> {
            let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&case).output()?;
            let golden = serde_json::from_str::<Value>(&fs_err::read_to_string(case.join("document.json"))?.replace("<version>", VERSION))?;
            let printed = serde_json::from_slice::<Value>(&output.stdout).ok();
            Ok(((case.clone(), ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), printed), (case, Ok(ExitCode::Ok), String::new(), Some(golden))))
        })
        .try_collect::<Vec<_>>()?
        .into_iter()
        .unzip();
    assert!(!want.is_empty(), "a case folder under {}", fixtures.display());
    assert_eq!(got, want, "each case: its folder, the exit status, an empty stderr, and stdout as one JSON document and nothing after it, `None` where it is none");
    Ok(())
}

#[test]
fn definition_prints_its_document_alone_on_stdout_and_its_own_logs_and_warnings_on_stderr() -> io::Result<()> {
    let definition = concat!(
        r#"import { writeSync } from "node:fs"; console.log("logging parts"); process.stdout.write("streaming parts\n"); writeSync(1, "writing parts\n"); process.emitWarning("unpinned parts"); "#,
        r#"const marker = 7; export { marker as "module.exports" }; "#,
        r#"export default { schema: "<version>", local: { daemons: [{ command: ["exporter"], id: "daemon:exporter" }] }, backend: "tools" };"#,
    );
    let root = folder(&[("package.json", "{}"), ("backend.ts", definition)])?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).env_remove("NODE_NO_WARNINGS").env_remove("NODE_REDIRECT_WARNINGS").output()?;
    let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    let mut written = stderr.lines().filter(|line| !line.starts_with("(Use `node --trace-warnings ")).collect::<Vec<_>>();
    written.sort_unstable();
    assert_eq!(
        (ExitCode::try_from(output.status), stdout),
        (Ok(ExitCode::Ok), format!(r#"{{"schema":"{VERSION}","local":{{"daemons":[{{"command":["exporter"],"id":"daemon:exporter"}}]}},"backend":"tools"}}"#).into()),
        "status, and the default export alone on stdout, in the key order `JSON.stringify` wrote, which neither sorted keys nor the fields of `Document` follow"
    );
    assert_matches!(
        &written,
        [warning, "logging parts", "streaming parts", "writing parts"] if warning.ends_with(") Warning: unpinned parts"),
        "the definition's own writes to stdout through `console`, its stream, and its descriptor, its warning, and no other line"
    );
    Ok(())
}

#[test]
fn definition_changed_between_two_runs_prints_its_new_document() -> io::Result<()> {
    let root = folder(&[("backend.ts", DOCUMENT)])?;
    let emitted = || {
        Command::new(env!("CARGO_BIN_EXE_zirbana"))
            .arg("emit")
            .current_dir(&root)
            .output()
            .map(|output| (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), String::from_utf8_lossy(&output.stdout).into_owned()))
    };
    let first = emitted()?;
    fs_err::write(root.path().join("backend.ts"), DOCUMENT.replace("<version>", VERSION).replace("tools", "shops"))?;
    assert_eq!(
        [first, emitted()?],
        [(Ok(ExitCode::Ok), String::new(), format!(r#"{{"schema":"{VERSION}","backend":"tools"}}"#)), (Ok(ExitCode::Ok), String::new(), format!(r#"{{"schema":"{VERSION}","backend":"shops"}}"#))],
        "status, an empty stderr, and the document of each run, the second after its definition changed"
    );
    Ok(())
}

#[test]
fn typed_definition_importing_another_typescript_file_prints_its_document_when_the_caller_turned_type_stripping_off() -> io::Result<()> {
    let definition = r#"import { name } from "./part.ts"; type Doc = { schema: string; backend: string }; const doc: Doc = { schema: "<version>", backend: name }; export default doc;"#;
    let root = folder(&[("part.ts", r#"export const name: string = "tools";"#), ("backend.ts", definition)])?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).env("NODE_OPTIONS", "--no-experimental-strip-types").output()?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout)),
        (Ok(ExitCode::Ok), "".into(), format!(r#"{{"schema":"{VERSION}","backend":"tools"}}"#).into()),
        "status, an empty stderr, and the document of a definition whose types Node strips"
    );
    Ok(())
}

#[test]
fn document_past_the_pipe_buffer_prints_whole_after_its_definition_read_stdin() -> io::Result<()> {
    let root = folder(&[("backend.ts", LONG_DOCUMENT)])?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).output()?;
    let document = format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{{"daemons":[{{"id":"daemon:exporter","command":["exporter","{}"]}}]}}}}"#, "a".repeat(200_000));
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout)),
        (Ok(ExitCode::Ok), "".into(), document.into()),
        "status, an empty stderr, and every byte of a document past what one write to a non-blocking pipe takes"
    );
    Ok(())
}

#[rstest]
#[case::failing_definition(&[("backend.ts", r#"throw new Error("definition broke: no machines");"#)], ExitCode::Config, &["definition broke: no machines", FAILED])]
#[case::failing_after_logs_past_the_pipe_buffer(
    &[("backend.ts", r#"console.log(`${"a".repeat(1 << 17)} logs end`); throw new Error("definition broke after its logs");"#)],
    ExitCode::Config,
    &["a logs end", "definition broke after its logs", FAILED]
)]
#[case::failing_beside_a_timer_it_left_running(&[("backend.ts", r#"setInterval(() => {}, 1000); throw new Error("broke beside its timer");"#)], ExitCode::Config, &["broke beside its timer", FAILED])]
#[case::failing_with_an_error_past_the_pipe_buffer(&[("backend.ts", r#"throw new Error(`${"a".repeat(1 << 17)} broke at its end`);"#)], ExitCode::Config, &["a broke at its end", FAILED])]
#[case::failing_after_a_document_it_refuses(&[("backend.ts", r#"export default { schema: "<version>", backend: "Tools" }; process.exitCode = 3;"#)], ExitCode::Config, &[FAILED, "exit status: 3"])]
#[case::killed_by_a_signal(&[("backend.ts", r#"process.kill(process.pid, "SIGKILL");"#)], ExitCode::Config, &[FAILED, "signal"])]
#[case::empty_under_a_typeless_package(&[("package.json", "{}"), ("backend.ts", "")], ExitCode::Config, &[UNPRINTED])]
#[case::logged_without_default_export(&[("backend.ts", r#"console.log('{"schema":"<version>","backend":"tools"}'); export const part = 1;"#)], ExitCode::Config, &[r#""backend":"tools"}"#, UNPRINTED])]
#[case::default_export_json_cannot_hold(&[("backend.ts", "export default () => {};")], ExitCode::Config, &[UNPRINTED])]
#[case::default_export_json_throws_on(&[("backend.ts", r#"export default { schema: "<version>", backend: "tools", size: 1n };"#)], ExitCode::Config, &["BigInt"])]
#[case::exports_of_a_typeless_package_not_a_number(&[("package.json", "{}"), ("backend.ts", "module.exports = NaN;")], ExitCode::Config, &[UNPRINTED])]
#[case::default_export_null(&[("backend.ts", "export default null;")], ExitCode::DataErr, &["this engine refuses: "])]
#[case::refused_document(&[("backend.ts", REFUSED)], ExitCode::DataErr, &["this engine refuses: ", "backend: `Tools`"])]
#[case::document_breaking_a_rule_across_its_fields(
    &[("backend.ts", r#"export default { schema: "<version>", backend: "tools", local: { daemons: [{ id: "daemon:api", command: ["a"] }, { id: "daemon:api", command: ["b"] }] } };"#)],
    ExitCode::DataErr,
    &["this engine refuses: ", "daemon:api"]
)]
fn definition_at_fault_exits_its_status_and_names_the_fault(#[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert_eq!(named.iter().copied().filter(|part| stderr.contains(part)).collect::<Vec<_>>(), named, "the parts stderr names: {stderr}");
    Ok(())
}

#[rstest]
#[case::field_of_a_record_a_builder_returned(
    concat!(
        "import { backend, daemon } from \"zirbana\";\n",
        "const first = daemon(\"first\", { command: [\"first\"] });\n",
        "const second = daemon(\"Second\", { command: [\"second\"] });\n",
        "export default backend(\"tools\", { local: { daemons: [first, second] } });\n",
    ),
    Some("refuses, written at backend.ts:3: local.daemons[1].id: "),
)]
#[case::field_the_writer_passed_beside_records_of_builders(
    concat!(
        "import { backend, daemon } from \"zirbana\";\n",
        "const first = daemon(\"first\", { command: [\"first\"] });\n",
        "export default backend(\"tools\", { local: { daemons: [first, { id: \"daemon:Second\", command: [\"second\"] }] } });\n",
    ),
    Some("refuses, written at backend.ts:3: local.daemons[1].id: "),
)]
#[case::field_of_no_record_a_builder_returned(REFUSED, None)]
#[case::rule_across_records_of_builders(
    concat!(
        "import { backend, daemon } from \"zirbana\";\n",
        "export default backend(\"tools\", { local: { daemons: [daemon(\"api\", { command: [\"a\"] }), daemon(\"api\", { command: [\"b\"] })] } });\n",
    ),
    None,
)]
fn refused_document_names_the_line_its_nearest_record_was_built_at_where_a_builder_returned_one(#[case] definition: &str, #[case] written: Option<&str>) -> io::Result<()> {
    let root = folder(&[("backend.ts", definition)])?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), written.is_none_or(|written| stderr.contains(written)), stderr.contains("written at")),
        (Ok(ExitCode::DataErr), b"".as_slice(), true, written.is_some()),
        "status, an empty stdout, and the file and line beside the refused path where a builder built the record nearest it, and none elsewhere: {stderr}"
    );
    Ok(())
}

#[rstest]
#[case::missing(|_: &Path| Ok(()), ExitCode::NoInput)]
#[case::unreadable(|file: &Path| try { fs_err::write(file, DOCUMENT)?; fs_err::set_permissions(file, Permissions::from_mode(0o000))? }, ExitCode::NoPerm)]
#[case::directory(|file: &Path| fs_err::create_dir(file), ExitCode::IoErr)]
fn definition_the_engine_cannot_read_exits_by_its_io_error(#[case] made: fn(&Path) -> io::Result<()>, #[case] status: ExitCode) -> io::Result<()> {
    let root = folder(&[])?;
    made(&root.path().join("backend.ts"))?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert!(stderr.contains("could not read the definition: ") && stderr.contains("`backend.ts`"), "stderr names the read that failed and `backend.ts`: {stderr}");
    Ok(())
}

#[rstest]
#[case::absent_from_path(&[])]
#[case::not_executable(&[("node", "#!/bin/sh\n")])]
fn node_that_cannot_start_exits_unavailable(#[case] programs: &[(&str, &str)]) -> io::Result<()> {
    let root = folder(&[programs, &[("backend.ts", DOCUMENT)]].concat())?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).env("PATH", ".").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Unavailable), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains("could not start node: "), "stderr names the program that did not start: {stderr}");
    Ok(())
}

#[rstest]
#[case::document(&["emit"], &[("backend.ts", DOCUMENT)])]
#[case::document_past_the_stdout_buffer(&["emit"], &[("backend.ts", LONG_DOCUMENT)])]
#[case::help(&["--help"], &[])]
fn reader_that_closed_stdout_ends_output_as_success(#[case] arguments: &[&str], #[case] files: &[(&str, &str)]) -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let root = folder(files)?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(arguments).current_dir(&root).stdout(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr)), (Ok(ExitCode::Ok), "".into()), "status, and an empty stderr: {arguments:?}");
    Ok(())
}

#[rstest]
#[case::usage(&["frobnicate"])]
#[case::definition(&["emit"])]
fn reader_that_closed_stderr_exits_by_its_io_error(#[case] arguments: &[&str]) -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let root = folder(&[])?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(arguments).current_dir(&root).stderr(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::TempFail), b"".as_slice()), "status of a broken pipe, and an empty stdout: {arguments:?}");
    Ok(())
}

#[rstest]
#[case::document(DOCUMENT)]
#[case::document_past_the_stdout_buffer(LONG_DOCUMENT)]
fn stdout_file_past_its_size_limit_exits_io_err(#[case] definition: &str) -> io::Result<()> {
    let root = folder(&[("backend.ts", definition)])?;
    let output = Command::new("sh").args(["-c", r#"trap "" XFSZ; ulimit -f 0; exec "$0" emit > document.json"#, env!("CARGO_BIN_EXE_zirbana")]).current_dir(&root).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::IoErr), "status: {stderr}");
    assert!(stderr.contains("could not print the document: "), "stderr names the write that failed and its cause: {stderr}");
    Ok(())
}

#[rstest]
#[case::help(r#"exec "$0" --help > out"#, &[])]
#[case::usage(r#"exec "$0" frobnicate 2> out"#, &[])]
#[case::refusal(r#"exec "$0" emit 2> out"#, &[("backend.ts", REFUSED)])]
fn report_into_a_file_past_its_size_limit_exits_io_err(#[case] command: &str, #[case] files: &[(&str, &str)]) -> io::Result<()> {
    let root = folder(files)?;
    let output = Command::new("sh").args(["-c", &format!(r#"trap "" XFSZ; ulimit -f 0; {command}"#), env!("CARGO_BIN_EXE_zirbana")]).current_dir(&root).output()?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()),
        (Ok(ExitCode::IoErr), b"".as_slice(), b"".as_slice()),
        "status, and no output on the streams left to the engine: {command}"
    );
    Ok(())
}

#[rstest]
#[case::no_command(&[], &["Usage: zirbana"])]
#[case::mistyped_command(&["emti"], &["emti", "emit", "Usage: zirbana"])]
#[case::argument_past_the_command(&["emit", "unexpected"], &["unexpected", "Usage: zirbana emit"])]
fn arguments_outside_a_command_exit_usage_and_print_it_on_stderr(#[case] arguments: &[&str], #[case] named: &[&str]) -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).args(arguments).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Usage), b"".as_slice()), "status, and an empty stdout: {arguments:?}");
    assert_eq!(named.iter().copied().filter(|part| stderr.contains(part)).collect::<Vec<_>>(), named, "the parts stderr names: {stderr}");
    Ok(())
}

#[rstest]
#[case::help("--help", &["Usage: zirbana", "emit "])]
#[case::version("--version", &[concat!("zirbana ", env!("CARGO_PKG_VERSION"))])]
fn help_and_version_print_on_stdout_and_exit_ok(#[case] flag: &str, #[case] opened: &[&str]) -> io::Result<()> {
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg(flag).output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr)), (Ok(ExitCode::Ok), "".into()), "status, and an empty stderr");
    assert_eq!(opened.iter().copied().filter(|part| stdout.lines().any(|line| line.trim_start().starts_with(part))).collect::<Vec<_>>(), opened, "the parts lines of stdout open with: {stdout}");
    Ok(())
}
