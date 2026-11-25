//! `zirbana emit`, run as the built binary: the document a definition in TypeScript or Python declares, printed on stdout, and each failure told apart by
//! exit status and stderr.

#![feature(deref_patterns, iterator_try_collect, try_blocks)]

use core::assert_matches;
use std::fs::Permissions;
use std::io;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use Language::{Python, TypeScript};
use rstest::rstest;
use serde_json::Value;
use sysexits::ExitCode;
use tempfile::TempDir;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The language of a case's definition, which decides what the engine runs under.
#[derive(Debug, Clone, Copy)]
enum Language {
    /// The caller's own `PATH`, where Node and the repository's `node_modules` are found.
    TypeScript,
    /// `PATH` holding the repository's environment alone, as `uv run` puts it first, so `python3` imports `zirbana`.
    Python,
}
const DOCUMENT: &str = r#"export default { schema: "<version>", backend: "tools" };"#;
const REFUSED: &str = r#"export default { schema: "<version>", backend: "Tools" };"#;
/// A document longer than the buffers of stdout and of a pipe, so its print reaches the reader before any flush.
const LONG_DOCUMENT: &str = r#"export default { schema: "<version>", backend: "tools", local: { daemons: [{ id: "daemon:exporter", command: ["exporter", "a".repeat(200000)] }] } };"#;
const FAILED: &str = "definition `backend.ts` failed: ";
const FAILED_PYTHON: &str = "definition `backend.py` failed: ";
const UNDECLARED: &str = "`backend.ts` declares no backend: it has no default export, or one JSON cannot hold";

/// Fresh directory holding these files, each `<version>` written as the engine's, removed when dropped.
fn folder(files: &[(&str, &str)]) -> io::Result<TempDir> {
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    files.iter().try_for_each(|(file, text)| fs_err::write(root.path().join(file), text.replace("<version>", VERSION)))?;
    Ok(root)
}

/// The engine's `emit` run in `root` under what a definition in `language` runs under.
fn emitted(root: &Path, language: Language) -> io::Result<Output> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    if matches!(language, Python) {
        command.env("PATH", fs_err::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.venv/bin"))?);
    }
    command.arg("emit").current_dir(root).output()
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Any JSON decodes into a `Value`, so its decode fails only at a line and column, with no field path to name")]
fn each_fixture_definition_prints_its_golden_document_alone() -> io::Result<()> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let cases = fs_err::read_dir(&fixtures)?.map(|entry| entry.and_then(|entry| entry.file_type().map(|kind| kind.is_dir().then(|| entry.path())))).try_collect::<Vec<_>>()?;
    let (got, want): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .flatten()
        .flat_map(|case| [("backend.ts", TypeScript), ("backend.py", Python)].map(|(file, language)| (case.clone(), file, language)))
        .map(|(case, file, language)| -> io::Result<_> {
            let root = folder(&[(file, &fs_err::read_to_string(case.join(file))?)])?;
            let output = emitted(root.path(), language)?;
            let golden = serde_json::from_str::<Value>(&fs_err::read_to_string(case.join("document.json"))?.replace("<version>", VERSION))?;
            let printed = serde_json::from_slice::<Value>(&output.stdout).ok();
            Ok(((case.clone(), file, ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), printed), (case, file, Ok(ExitCode::Ok), String::new(), Some(golden))))
        })
        .try_collect::<Vec<_>>()?
        .into_iter()
        .unzip();
    assert!(!want.is_empty(), "a case folder under {}", fixtures.display());
    assert_eq!(
        got, want,
        "each case, run from a folder holding its one definition: its folder and file, the exit status, an empty stderr, and stdout as one JSON document and nothing after it, `None` where it is none"
    );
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
    let run = || {
        emitted(root.path(), TypeScript).map(|output| (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), String::from_utf8_lossy(&output.stdout).into_owned()))
    };
    let first = run()?;
    fs_err::write(root.path().join("backend.ts"), DOCUMENT.replace("<version>", VERSION).replace("tools", "shops"))?;
    assert_eq!(
        [first, run()?],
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
fn document_past_the_pipe_buffer_prints_whole() -> io::Result<()> {
    let root = folder(&[("backend.ts", LONG_DOCUMENT)])?;
    let output = emitted(root.path(), TypeScript)?;
    let document = format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{{"daemons":[{{"id":"daemon:exporter","command":["exporter","{}"]}}]}}}}"#, "a".repeat(200_000));
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout)),
        (Ok(ExitCode::Ok), "".into(), document.into()),
        "status, an empty stderr, and every byte of a document past what one write to a pipe takes"
    );
    Ok(())
}

#[rstest]
#[case::typescript(&[("backend.ts", r#"export default { schema: "<version>", backend: import.meta.main ? "main" : "tools" };"#)], TypeScript, "tools")]
#[case::python(&[("backend.py", "from zirbana import backend\n\ntools = backend(__name__)\n")], Python, "backend")]
fn definition_runs_as_a_module_imported_under_its_file_name(#[case] files: &[(&str, &str)], #[case] language: Language, #[case] named: &str) -> io::Result<()> {
    let root = folder(files)?;
    let output = emitted(root.path(), language)?;
    #[expect(clippy::disallowed_methods, reason = "Any JSON decodes into a `Value`, so its decode fails only at a line and column, with no field path to name")]
    let printed = serde_json::from_slice::<Value>(&output.stdout).ok();
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr), printed),
        (Ok(ExitCode::Ok), "".into(), Some(serde_json::json!({ "schema": VERSION, "backend": named }))),
        "status, an empty stderr, and a document naming the backend as no main module and, in Python, as the module `backend`"
    );
    Ok(())
}

#[rstest]
#[case::failing_definition(&[("backend.ts", r#"throw new Error("definition broke: no machines");"#)], TypeScript, ExitCode::Config, &["definition broke: no machines", FAILED])]
#[case::failing_beside_a_timer_it_left_running(
    &[("backend.ts", r#"setInterval(() => {}, 1000); throw new Error("broke beside its timer");"#)],
    TypeScript,
    ExitCode::Config,
    &["broke beside its timer", FAILED],
)]
#[case::failing_with_an_error_past_the_pipe_buffer(&[("backend.ts", r#"throw new Error(`${"a".repeat(1 << 17)} broke at its end`);"#)], TypeScript, ExitCode::Config, &["a broke at its end", FAILED])]
#[case::failing_after_a_document_it_refuses(
    &[("backend.ts", r#"export default { schema: "<version>", backend: "Tools" }; process.exitCode = 3;"#)],
    TypeScript,
    ExitCode::Config,
    &[FAILED, "exit status: 3"],
)]
#[case::killed_by_a_signal(&[("backend.ts", r#"process.kill(process.pid, "SIGKILL");"#)], TypeScript, ExitCode::Config, &[FAILED, "signal"])]
#[case::ending_before_its_document(
    &[("backend.ts", r#"process.exit(0); export default { schema: "<version>", backend: "tools" };"#)],
    TypeScript,
    ExitCode::Config,
    &["definition `backend.ts` ended before its document was written"],
)]
#[case::empty_under_a_typeless_package(&[("package.json", "{}"), ("backend.ts", "")], TypeScript, ExitCode::Config, &[UNDECLARED, FAILED])]
#[case::logged_without_default_export(
    &[("backend.ts", r#"console.log('{"schema":"<version>","backend":"tools"}'); export const part = 1;"#)],
    TypeScript,
    ExitCode::Config,
    &[r#""backend":"tools"}"#, UNDECLARED],
)]
#[case::default_export_json_cannot_hold(&[("backend.ts", "export default () => {};")], TypeScript, ExitCode::Config, &[UNDECLARED, FAILED])]
#[case::default_export_json_throws_on(&[("backend.ts", r#"export default { schema: "<version>", backend: "tools", size: 1n };"#)], TypeScript, ExitCode::Config, &["BigInt", FAILED])]
#[case::exports_of_a_typeless_package_not_a_number(&[("package.json", "{}"), ("backend.ts", "module.exports = NaN;")], TypeScript, ExitCode::Config, &[UNDECLARED, FAILED])]
#[case::default_export_null(&[("backend.ts", "export default null;")], TypeScript, ExitCode::DataErr, &["this engine refuses: "])]
#[case::refused_document(&[("backend.ts", REFUSED)], TypeScript, ExitCode::DataErr, &["this engine refuses: ", "backend: `Tools`"])]
#[case::document_breaking_a_rule_across_its_fields(
    &[("backend.ts", r#"export default { schema: "<version>", backend: "tools", local: { daemons: [{ id: "daemon:api", command: ["a"] }, { id: "daemon:api", command: ["b"] }] } };"#)],
    TypeScript,
    ExitCode::DataErr,
    &["this engine refuses: ", "daemon:api"]
)]
#[case::folder_holding_both_definitions(
    &[("backend.ts", DOCUMENT), ("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\n")],
    Python,
    ExitCode::Config,
    &["`backend.ts`", "`backend.py`"],
)]
#[case::python_failing(&[("backend.py", "raise RuntimeError(\"definition broke: no machines\")\n")], Python, ExitCode::Config, &["definition broke: no machines", FAILED_PYTHON])]
#[case::python_of_a_syntax_error(&[("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\"\n")], Python, ExitCode::Config, &["SyntaxError", FAILED_PYTHON])]
#[case::python_declaring_no_backend(
    &[("backend.py", "from zirbana import daemon\n\nfirst = daemon(\"first\", command=[\"first\"])\n")],
    Python,
    ExitCode::Config,
    &["`backend.py` declares no backend: no module-level value is one `backend(...)` returned", FAILED_PYTHON]
)]
#[case::python_declaring_two_backends(
    &[("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\nshops = backend(\"shops\")\n")],
    Python,
    ExitCode::Config,
    &["`backend.py` declares 2 backends", "`tools`", "`shops`", FAILED_PYTHON]
)]
#[case::python_ending_before_its_document(
    &[("backend.py", "import sys\n\nfrom zirbana import backend\n\nsys.exit(0)\ntools = backend(\"tools\")\n")],
    Python,
    ExitCode::Config,
    &["definition `backend.py` ended before its document was written"]
)]
#[case::python_failing_after_a_document_it_refuses(
    &[("backend.py", "from zirbana import backend\n\ntools = backend(\"Tools\")\nraise SystemExit(3)\n")],
    Python,
    ExitCode::Config,
    &[FAILED_PYTHON, "exit status: 3"]
)]
#[case::python_killed_by_a_signal(&[("backend.py", "import os\nimport signal\n\nos.kill(os.getpid(), signal.SIGKILL)\n")], Python, ExitCode::Config, &[FAILED_PYTHON, "signal"])]
#[case::python_refused_document(
    &[("backend.py", "from zirbana import backend\n\ntools = backend(\"Tools\")\n")],
    Python,
    ExitCode::DataErr,
    &["this engine refuses, written at backend.py:3: ", "backend: `Tools`"]
)]
fn definition_at_fault_exits_its_status_and_names_the_fault(#[case] files: &[(&str, &str)], #[case] language: Language, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    let output = emitted(root.path(), language)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert_eq!(named.iter().copied().filter(|part| stderr.contains(part)).collect::<Vec<_>>(), named, "the parts stderr names: {stderr}");
    Ok(())
}

#[rstest]
#[case::typescript("backend.ts", r#"console.log(`${"a".repeat(1 << 20)} logs end`); throw new Error("definition broke after its logs");"#, TypeScript, FAILED)]
#[case::python("backend.py", "print(f\"{'a' * (1 << 20)} logs end\")\nraise RuntimeError(\"definition broke after its logs\")\n", Python, FAILED_PYTHON)]
fn definition_logging_past_the_pipe_buffer_then_failing_delivers_every_byte_and_its_report(
    #[case] file: &str,
    #[case] definition: &str,
    #[case] language: Language,
    #[case] failed: &str,
) -> io::Result<()> {
    let root = folder(&[(file, definition)])?;
    let output = emitted(root.path(), language)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let logged = format!("{} logs end", "a".repeat(1 << 20));
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.is_empty(), stderr.contains(&logged), stderr.contains("definition broke after its logs"), stderr.contains(failed)),
        (Ok(ExitCode::Config), true, true, true, true),
        "status, an empty stdout, and on stderr every byte the definition logged, its runtime's report of the throw, and the engine's sentence"
    );
    Ok(())
}

#[test]
fn definition_holds_no_descriptor_of_the_engine_beside_the_ones_node_holds_alone() -> io::Result<()> {
    let listed = r#"import { readdirSync } from "node:fs"; const held = JSON.stringify(readdirSync("/dev/fd").map(Number).sort((a, b) => a - b).map(String));"#;
    let root =
        folder(&[("backend.ts", &format!(r#"{listed} export default {{ schema: "<version>", backend: "tools", local: {{ daemons: [{{ id: "daemon:held", command: JSON.parse(held) }}] }} }};"#))])?;
    // Node started by this test at once, with the stdin, stdout, and stderr the engine gives a definition, lists the descriptors Node holds of its own.
    let engine = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let alone = Command::new("node").args(["--input-type=module", "--eval", &format!("{listed} process.stdout.write(held);")]).stdin(Stdio::null()).stderr(Stdio::piped()).output()?;
    let output = engine.wait_with_output()?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout)),
        (
            Ok(ExitCode::Ok),
            "".into(),
            format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{{"daemons":[{{"id":"daemon:held","command":{}}}]}}}}"#, String::from_utf8_lossy(&alone.stdout)).into()
        ),
        "status, an empty stderr, and the descriptors the definition holds, those Node started alone holds"
    );
    Ok(())
}

#[rstest]
#[case::field_of_a_record_a_builder_returned(
    "backend.ts",
    concat!(
        "import { backend, daemon } from \"zirbana\";\n",
        "const first = daemon(\"first\", { command: [\"first\"] });\n",
        "const second = daemon(\"Second\", { command: [\"second\"] });\n",
        "export default backend(\"tools\", { local: { daemons: [first, second] } });\n",
    ),
    TypeScript,
    Some("refuses, written at backend.ts:3: local.daemons[1].id: "),
)]
#[case::field_the_writer_passed_beside_records_of_builders(
    "backend.ts",
    concat!(
        "import { backend, daemon } from \"zirbana\";\n",
        "const first = daemon(\"first\", { command: [\"first\"] });\n",
        "export default backend(\"tools\", { local: { daemons: [first, { id: \"daemon:Second\", command: [\"second\"] }] } });\n",
    ),
    TypeScript,
    Some("refuses, written at backend.ts:3: local.daemons[1].id: "),
)]
#[case::field_of_no_record_a_builder_returned("backend.ts", REFUSED, TypeScript, None)]
#[case::rule_across_records_of_builders(
    "backend.ts",
    concat!(
        "import { backend, daemon } from \"zirbana\";\n",
        "export default backend(\"tools\", { local: { daemons: [daemon(\"api\", { command: [\"a\"] }), daemon(\"api\", { command: [\"b\"] })] } });\n",
    ),
    TypeScript,
    None,
)]
#[case::python_field_of_a_record_a_builder_returned(
    "backend.py",
    concat!(
        "from zirbana import backend, daemon\n",
        "first = daemon(\"first\", command=[\"first\"])\n",
        "second = daemon(\"Second\", command=[\"second\"])\n",
        "tools = backend(\"tools\", local={\"daemons\": [first, second]})\n",
    ),
    Python,
    Some("refuses, written at backend.py:3: local.daemons[1].id: "),
)]
#[case::python_field_the_writer_passed_beside_records_of_builders(
    "backend.py",
    concat!(
        "from zirbana import backend, daemon\n",
        "first = daemon(\"first\", command=[\"first\"])\n",
        "tools = backend(\"tools\", local={\"daemons\": [first, {\"id\": \"daemon:Second\", \"command\": [\"second\"]}]})\n",
    ),
    Python,
    Some("refuses, written at backend.py:3: local.daemons[1].id: "),
)]
#[case::python_field_of_a_record_built_in_another_module_of_the_writer(
    "backend.py",
    concat!("from zirbana import backend\n", "from part import second\n", "tools = backend(\"tools\", local={\"daemons\": [second]})\n"),
    Python,
    Some("refuses, written at part.py:2: local.daemons[0].id: "),
)]
#[case::python_rule_across_records_of_builders(
    "backend.py",
    concat!("from zirbana import backend, daemon\n", "tools = backend(\"tools\", local={\"daemons\": [daemon(\"api\", command=[\"a\"]), daemon(\"api\", command=[\"b\"])]})\n"),
    Python,
    None,
)]
fn refused_document_names_the_line_its_nearest_record_was_built_at_where_a_builder_returned_one(
    #[case] file: &str,
    #[case] definition: &str,
    #[case] language: Language,
    #[case] written: Option<&str>,
) -> io::Result<()> {
    let root = folder(&[(file, definition), ("part.py", "from zirbana import daemon\nsecond = daemon(\"Second\", command=[\"second\"])\n")])?;
    let output = emitted(root.path(), language)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), written.is_none_or(|written| stderr.contains(written)), stderr.contains("written at")),
        (Ok(ExitCode::DataErr), b"".as_slice(), true, written.is_some()),
        "status, an empty stdout, and the file and line beside the refused path where a builder built the record nearest it, and none elsewhere: {stderr}"
    );
    Ok(())
}

/// Two ways Node can still cut short what a definition writes, which open row 156 of `docs/STANDARD.md` holds: each fails with no document, and what reaches
/// stderr past the engine's own sentence is not stated, since Node drops what a pipe still holds when it exits on an uncaught throw or with a handle of the
/// definition's own still writing.
#[rstest]
#[case::throw_from_a_timer_after_the_module_evaluated(r#"setTimeout(() => { throw new Error("broke after its module evaluated"); }, 10); export default { schema: "<version>", backend: "tools" };"#)]
#[case::throw_after_writes_through_its_own_handle_on_stderr(
    r#"import { Socket } from "node:net"; new Socket({ fd: 2, readable: false }).write("a".repeat(1 << 20)); throw new Error("broke after its own writes");"#
)]
fn definition_node_cuts_short_fails_with_no_document(#[case] definition: &str) -> io::Result<()> {
    let root = folder(&[("backend.ts", definition)])?;
    let output = emitted(root.path(), TypeScript)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), stderr.contains(FAILED)),
        (Ok(ExitCode::Config), b"".as_slice(), true),
        "status, no document on stdout though the runner wrote it before the timer threw, and the engine's sentence"
    );
    Ok(())
}

#[rstest]
#[case::missing(|_: &Path| Ok(()), ExitCode::NoInput, &["`backend.ts`", "`backend.py`"])]
#[case::unreadable(
    |root: &Path| try { fs_err::write(root.join("backend.ts"), DOCUMENT)?; fs_err::set_permissions(root.join("backend.ts"), Permissions::from_mode(0o000))? },
    ExitCode::NoPerm,
    &["could not read the definition: ", "`backend.ts`"],
)]
#[case::python_unreadable(
    |root: &Path| try { fs_err::write(root.join("backend.py"), "")?; fs_err::set_permissions(root.join("backend.py"), Permissions::from_mode(0o000))? },
    ExitCode::NoPerm,
    &["could not read the definition: ", "`backend.py`"],
)]
#[case::directory(|root: &Path| fs_err::create_dir(root.join("backend.ts")), ExitCode::IoErr, &["could not read the definition: ", "`backend.ts`"])]
fn definition_the_engine_cannot_read_exits_by_its_io_error(#[case] made: fn(&Path) -> io::Result<()>, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(&[])?;
    made(root.path())?;
    let output = emitted(root.path(), TypeScript)?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert_eq!(named.iter().copied().filter(|part| stderr.contains(part)).collect::<Vec<_>>(), named, "the parts stderr names: {stderr}");
    Ok(())
}

#[rstest]
#[case::node_absent_from_path("backend.ts", "node", &[])]
#[case::node_not_executable("backend.ts", "node", &[("node", "#!/bin/sh\n")])]
#[case::python_absent_from_path("backend.py", "python3", &[])]
#[case::python_not_executable("backend.py", "python3", &[("python3", "#!/bin/sh\n")])]
fn runtime_that_cannot_start_exits_unavailable(#[case] file: &str, #[case] program: &str, #[case] programs: &[(&str, &str)]) -> io::Result<()> {
    let root = folder(&[programs, &[(file, DOCUMENT)]].concat())?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(&root).env("PATH", ".").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::Unavailable), b"".as_slice()), "status, and an empty stdout");
    assert!(stderr.contains(&format!("could not start {program}: ")), "stderr names the program that did not start: {stderr}");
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
fn stdout_the_engine_cannot_write_exits_io_err(#[case] definition: &str) -> io::Result<()> {
    let root = folder(&[("backend.ts", definition)])?;
    let output = Command::new("sh").args(["-c", r#"exec "$0" emit 1< backend.ts"#, env!("CARGO_BIN_EXE_zirbana")]).current_dir(&root).output()?;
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
