//! `zirbana emit`, run as the built binary: the document a definition in TypeScript or Python declares, printed on stdout, and each failure told apart by
//! exit status and stderr.

#![feature(iterator_try_collect, try_blocks)]

use core::iter;
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::{env, io};

use rstest::rstest;
use serde_json::Value;
use sysexits::ExitCode;
use sysexits::error::TryFromExitStatusError;
use tempfile::TempDir;

const VERSION: &str = env!("CARGO_PKG_VERSION");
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

/// `PATH` holding the repository's Python environment first, as `uv run` puts it, so `python3` imports `zirbana`, then the caller's own, where Node and
/// the repository's `node_modules` are found.
#[expect(clippy::disallowed_methods, reason = "The child's `PATH` extends the test's own, which no argument of a test harness parses")]
fn path() -> io::Result<OsString> {
    let python = fs_err::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.venv/bin"))?;
    let caller = env::var_os("PATH");
    env::join_paths(iter::once(python).chain(caller.iter().flat_map(env::split_paths))).map_err(io::Error::other)
}

/// The engine run in `root` with `arguments` under [`path`].
fn engine(root: &Path, arguments: &[&str]) -> io::Result<Command> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    command.args(arguments).current_dir(root).env("PATH", path()?);
    Ok(command)
}

/// Exit status and stderr of `output`, beside its stdout as one JSON document, `None` where it is none.
#[expect(clippy::disallowed_methods, reason = "Any JSON decodes into a `Value`, so its decode fails only at a line and column, with no field path to name")]
fn printed(output: &Output) -> (Result<ExitCode, TryFromExitStatusError>, String, Option<Value>) {
    (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), serde_json::from_slice(&output.stdout).ok())
}

/// Asserts that `stream` names each of `parts` after the one before it.
#[track_caller]
fn assert_named_in_order(stream: &str, parts: &[&str]) {
    let mut rest = stream;
    let named = parts.iter().copied().take_while(|part| rest.split_once(part).map(|(_, after)| rest = after).is_some()).collect::<Vec<_>>();
    assert_eq!(named, parts, "the parts the stream names, in order: {stream}");
}

#[test]
#[expect(clippy::disallowed_methods, reason = "Any JSON decodes into a `Value`, so its decode fails only at a line and column, with no field path to name")]
fn each_fixture_definition_prints_its_golden_document_alone() -> io::Result<()> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let cases = fs_err::read_dir(&fixtures)?.map(|entry| entry.and_then(|entry| entry.file_type().map(|kind| kind.is_dir().then(|| entry.path())))).try_collect::<Vec<_>>()?;
    // Every run starts before the first is read, so the runs overlap as the cases of a table would, and each folder lives until its run is read.
    let started = cases
        .into_iter()
        .flatten()
        .flat_map(|case| ["backend.ts", "backend.py"].map(|file| (case.clone(), file)))
        .map(|(case, file)| -> io::Result<_> {
            let root = folder(&[(file, &fs_err::read_to_string(case.join(file))?)])?;
            let golden = serde_json::from_str::<Value>(&fs_err::read_to_string(case.join("document.json"))?.replace("<version>", VERSION))?;
            let run = engine(root.path(), &["emit"])?.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
            Ok((case, file, golden, root, run))
        })
        .try_collect::<Vec<_>>()?;
    let (got, want): (Vec<_>, Vec<_>) = started
        .into_iter()
        .map(|(case, file, golden, _root, run)| run.wait_with_output().map(|output| ((case.clone(), file, printed(&output)), (case, file, (Ok(ExitCode::Ok), String::new(), Some(golden))))))
        .try_collect::<Vec<_>>()?
        .into_iter()
        .unzip();
    assert!(!want.is_empty(), "a case folder under {}", fixtures.display());
    assert_eq!(got, want, "each case, run from a folder holding its one definition: its folder and file, the exit status, an empty stderr, and its document");
    Ok(())
}

#[rstest]
#[case::typescript(
    &[
        ("package.json", "{}"),
        ("backend.ts", concat!(
            r#"import { writeSync } from "node:fs"; console.log("logging parts"); process.stdout.write("streaming parts\n"); writeSync(1, "writing parts\n"); "#,
            r#"process.emitWarning("unpinned parts"); const marker = 7; export { marker as "module.exports" }; "#,
            r#"export default { schema: "<version>", local: { daemons: [{ command: ["exporter"], id: "daemon:exporter" }] }, backend: "tools" };"#,
        )),
    ],
    r#"{"schema":"<version>","local":{"daemons":[{"command":["exporter"],"id":"daemon:exporter"}]},"backend":"tools"}"#,
    &["logging parts", "streaming parts", "writing parts", ") Warning: unpinned parts", "[MODULE_TYPELESS_PACKAGE_JSON] Warning: "],
)]
#[case::python(
    &[(
        "backend.py",
        concat!(
            "import os, sys, warnings\nfrom zirbana import backend\n\nprint(\"logging parts\")\nsys.stdout.write(\"streaming parts\\n\")\n",
            "os.write(1, b\"writing parts\\n\")\nwarnings.warn(\"unpinned parts\")\ntools = backend(\"tools\")\n",
        ),
    )],
    r#"{"backend": "tools", "schema": "<version>"}"#,
    &["logging parts", "streaming parts", "writing parts", "UserWarning: unpinned parts"],
)]
fn definition_prints_its_document_alone_on_stdout_and_its_own_writes_and_warnings_on_stderr(#[case] files: &[(&str, &str)], #[case] document: &str, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    let output = engine(root.path(), &["emit"])?.env_remove("NODE_NO_WARNINGS").env_remove("NODE_REDIRECT_WARNINGS").env_remove("PYTHONWARNINGS").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stdout)),
        (Ok(ExitCode::Ok), document.replace("<version>", VERSION).into()),
        "status, and stdout the document alone, in the key order its runner wrote, which neither sorted keys nor the fields of `Document` follow: {stderr}"
    );
    // Writes through a buffer and around it reach stderr in no order a runtime states.
    assert_eq!(named.iter().copied().filter(|part| stderr.contains(part)).collect::<Vec<_>>(), named, "the parts stderr names: {stderr}");
    Ok(())
}

#[rstest]
#[case::typescript("backend.ts", DOCUMENT)]
#[case::python("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\n")]
fn definition_changed_between_two_runs_prints_its_new_document(#[case] file: &str, #[case] definition: &str) -> io::Result<()> {
    let root = folder(&[(file, definition)])?;
    let first = printed(&engine(root.path(), &["emit"])?.output()?);
    fs_err::write(root.path().join(file), definition.replace("<version>", VERSION).replace("tools", "shops"))?;
    assert_eq!(
        [first, printed(&engine(root.path(), &["emit"])?.output()?)],
        ["tools", "shops"].map(|backend| (Ok(ExitCode::Ok), String::new(), Some(serde_json::json!({ "schema": VERSION, "backend": backend })))),
        "status, an empty stderr, and the document of each run, the second at once after its definition changed by no byte of its length"
    );
    Ok(())
}

#[rstest]
#[case::typescript_with_type_stripping_off(
    &[
        ("part.ts", r#"export const name: string = "tools";"#),
        ("backend.ts", r#"import { name } from "./part.ts"; type Doc = { schema: string; backend: string }; const doc: Doc = { schema: "<version>", backend: name }; export default doc;"#),
    ],
    ("NODE_OPTIONS", "--no-experimental-strip-types"),
)]
#[case::python_with_its_folder_off_the_module_path(
    &[("part.py", "name = \"tools\"\n"), ("backend.py", "from part import name\nfrom zirbana import backend\n\ntools = backend(name)\n")],
    ("PYTHONSAFEPATH", "1"),
)]
fn caller_setting_that_would_keep_the_runner_from_the_definition_leaves_the_run_as_written(#[case] files: &[(&str, &str)], #[case] setting: (&str, &str)) -> io::Result<()> {
    let root = folder(files)?;
    assert_eq!(
        printed(&engine(root.path(), &["emit"])?.env(setting.0, setting.1).output()?),
        (Ok(ExitCode::Ok), String::new(), Some(serde_json::json!({ "schema": VERSION, "backend": "tools" }))),
        "status, an empty stderr, and the document of a definition that imports a file beside it, under {setting:?}"
    );
    Ok(())
}

#[test]
fn document_past_the_pipe_buffer_prints_whole() -> io::Result<()> {
    let root = folder(&[("backend.ts", LONG_DOCUMENT)])?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let document = format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{{"daemons":[{{"id":"daemon:exporter","command":["exporter","{}"]}}]}}}}"#, "a".repeat(200_000));
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr), String::from_utf8_lossy(&output.stdout)),
        (Ok(ExitCode::Ok), "".into(), document.into()),
        "status, an empty stderr, and every byte of a document past what one write to a pipe takes"
    );
    Ok(())
}

#[rstest]
#[case::typescript("backend.ts", r#"export default { schema: "<version>", backend: import.meta.main ? "main" : "tools" };"#, "tools")]
#[case::python("backend.py", "from zirbana import backend\n\ntools = backend(__name__)\n", "backend")]
fn definition_runs_as_a_module_imported_under_its_file_name(#[case] file: &str, #[case] definition: &str, #[case] named: &str) -> io::Result<()> {
    let root = folder(&[(file, definition)])?;
    assert_eq!(
        printed(&engine(root.path(), &["emit"])?.output()?),
        (Ok(ExitCode::Ok), String::new(), Some(serde_json::json!({ "schema": VERSION, "backend": named }))),
        "status, an empty stderr, and a document naming the backend as no main module and, in Python, as the module `backend`"
    );
    Ok(())
}

#[rstest]
#[case::failing(&[("backend.ts", r#"throw new Error("definition broke: no machines");"#)], ExitCode::Config, &["definition broke: no machines", FAILED])]
#[case::failing_beside_a_timer_it_left_running(
    &[("backend.ts", r#"setInterval(() => {}, 1000); throw new Error("broke beside its timer");"#)],
    ExitCode::Config,
    &["broke beside its timer", FAILED],
)]
#[case::failing_with_an_error_past_the_pipe_buffer(&[("backend.ts", r#"throw new Error(`${"a".repeat(1 << 17)} broke at its end`);"#)], ExitCode::Config, &["a broke at its end", FAILED])]
#[case::failing_after_logs_past_the_pipe_buffer(
    &[("backend.ts", r#"console.log(`${"a".repeat(1 << 20)} logs end`); throw new Error("definition broke after its logs");"#)],
    ExitCode::Config,
    &["a logs end", "definition broke after its logs", FAILED],
)]
#[case::failing_after_a_document_it_refuses(
    &[("backend.ts", r#"export default { schema: "<version>", backend: "Tools" }; process.exitCode = 3;"#)],
    ExitCode::Config,
    &[FAILED, "exit status: 3"],
)]
#[case::killed_by_a_signal(&[("backend.ts", r#"process.kill(process.pid, "SIGKILL");"#)], ExitCode::Config, &[FAILED, "signal"])]
#[case::ending_before_its_document(
    &[("backend.ts", r#"process.exit(0); export default { schema: "<version>", backend: "tools" };"#)],
    ExitCode::Config,
    &["definition `backend.ts` ended before its document was written"],
)]
// Two ways Node can still cut short what a definition writes, which open row 156 of `docs/STANDARD.md` holds: each fails with no document, and what reaches
// stderr past the engine's own sentence is not stated, since Node drops what a pipe still holds when it exits on an uncaught throw or with a handle of the
// definition's own still writing.
#[case::throwing_from_a_timer_after_its_module_evaluated(
    &[("backend.ts", r#"setTimeout(() => { throw new Error("broke after its module evaluated"); }, 10); export default { schema: "<version>", backend: "tools" };"#)],
    ExitCode::Config,
    &[FAILED],
)]
#[case::throwing_after_writes_through_its_own_handle_on_stderr(
    &[("backend.ts", r#"import { Socket } from "node:net"; new Socket({ fd: 2, readable: false }).write("a".repeat(1 << 20)); throw new Error("broke after its own writes");"#)],
    ExitCode::Config,
    &[FAILED],
)]
#[case::empty_under_a_typeless_package(&[("package.json", "{}"), ("backend.ts", "")], ExitCode::Config, &[UNDECLARED, FAILED])]
#[case::logged_without_default_export(
    &[("backend.ts", r#"console.log('{"schema":"<version>","backend":"tools"}'); export const part = 1;"#)],
    ExitCode::Config,
    &[r#""backend":"tools"}"#, UNDECLARED],
)]
#[case::default_export_json_cannot_hold(&[("backend.ts", "export default () => {};")], ExitCode::Config, &[UNDECLARED, FAILED])]
#[case::default_export_json_throws_on(&[("backend.ts", r#"export default { schema: "<version>", backend: "tools", size: 1n };"#)], ExitCode::Config, &["BigInt", FAILED])]
#[case::exports_of_a_typeless_package_not_a_number(&[("package.json", "{}"), ("backend.ts", "module.exports = NaN;")], ExitCode::Config, &[UNDECLARED, FAILED])]
#[case::default_export_null(&[("backend.ts", "export default null;")], ExitCode::DataErr, &["this engine refuses: "])]
#[case::field_of_no_record_a_builder_returned(&[("backend.ts", REFUSED)], ExitCode::DataErr, &["this engine refuses: ", "backend: `Tools`"])]
#[case::field_of_the_record_of_its_backend(
    &[("backend.ts", "import { backend } from \"zirbana\";\nexport default backend(\"Tools\");\n")],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:2: backend: "],
)]
#[case::field_of_a_record_a_builder_returned(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"first\", { command: [\"first\"] });\n",
        "const second = daemon(\"Second\", { command: [\"second\"] });\nexport default backend(\"tools\", { local: { daemons: [first, second] } });\n",
    ))],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:3: local.daemons[1].id: "],
)]
#[case::field_the_writer_passed_beside_records_of_builders(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"first\", { command: [\"first\"] });\n",
        "export default backend(\"tools\", { local: { daemons: [first, { id: \"daemon:Second\", command: [\"second\"] }] } });\n",
    ))],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:3: local.daemons[1].id: "],
)]
#[case::field_of_a_record_its_writer_logged(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"First\", { command: [\"first\"] });\nconsole.log(first);\n",
        "export default backend(\"tools\", { local: { daemons: [first] } });\n",
    ))],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:2: local.daemons[0].id: "],
)]
#[case::field_of_a_record_built_in_another_module_of_the_writer(
    &[
        ("part.ts", "import { daemon } from \"zirbana\";\nexport const second = daemon(\"Second\", { command: [\"second\"] });\n"),
        ("backend.ts", "import { backend } from \"zirbana\";\nimport { second } from \"./part.ts\";\nexport default backend(\"tools\", { local: { daemons: [second] } });\n"),
    ],
    ExitCode::DataErr,
    &["refuses, written at part.ts:2: local.daemons[0].id: "],
)]
// A frame of code `new Function` compiled names no file, and one of a `vm` context names the file its caller gave, which is no path: the writer's call is
// the first frame past each.
#[case::field_of_a_record_built_by_a_function_of_no_file(
    &[("backend.ts", "import { backend } from \"zirbana\";\nexport default new Function(\"backend\", \"return backend('Tools');\")(backend);\n")],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:2: backend: "],
)]
#[case::field_of_a_record_built_in_a_context_of_another_name(
    &[("backend.ts", "import vm from \"node:vm\";\nimport { backend } from \"zirbana\";\nexport default vm.runInNewContext(\"backend('Tools')\", { backend }, { filename: \"virtual.ts\" });\n")],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:3: backend: "],
)]
// A rule across records names the record that repeats the subject of its first refusal.
#[case::rule_across_records_of_builders(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"api\", { command: [\"a\"] });\n",
        "const second = daemon(\"api\", { command: [\"b\"] });\nexport default backend(\"tools\", { local: { daemons: [first, second] } });\n",
    ))],
    ExitCode::DataErr,
    &["refuses, written at backend.ts:3: ", "`daemon:api`"],
)]
#[case::document_already_in_its_folder(
    &[("backend.ts", concat!(
        r#"import { writeFileSync } from "node:fs"; writeFileSync(`${process.env.ZIRBANA_OUTDIR}/document.json`, "{}"); "#,
        r#"export default { schema: "<version>", backend: "tools" };"#,
    ))],
    ExitCode::Config,
    &["EEXIST", FAILED],
)]
#[case::document_the_engine_cannot_read(
    &[("backend.ts", r#"import { mkdirSync } from "node:fs"; mkdirSync(`${process.env.ZIRBANA_OUTDIR}/document.json`); process.exit(0);"#)],
    ExitCode::IoErr,
    &["document.json"],
)]
#[case::folder_holding_both_definitions(
    &[("backend.ts", DOCUMENT), ("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\n")],
    ExitCode::Config,
    &["`backend.ts`", "`backend.py`"],
)]
#[case::python_failing(&[("backend.py", "raise RuntimeError(\"definition broke: no machines\")\n")], ExitCode::Config, &["definition broke: no machines", FAILED_PYTHON])]
#[case::python_failing_after_logs_past_the_pipe_buffer(
    &[("backend.py", "print(f\"{'a' * (1 << 20)} logs end\")\nraise RuntimeError(\"definition broke after its logs\")\n")],
    ExitCode::Config,
    &["a logs end", "definition broke after its logs", FAILED_PYTHON],
)]
#[case::python_failing_after_a_document_it_refuses(
    &[("backend.py", "import atexit, os\nfrom zirbana import backend\n\ntools = backend(\"Tools\")\natexit.register(os._exit, 3)\n")],
    ExitCode::Config,
    &[FAILED_PYTHON, "exit status: 3"],
)]
#[case::python_killed_by_a_signal(&[("backend.py", "import os\nimport signal\n\nos.kill(os.getpid(), signal.SIGKILL)\n")], ExitCode::Config, &[FAILED_PYTHON, "signal"])]
#[case::python_ending_before_its_document(
    &[("backend.py", "import sys\n\nfrom zirbana import backend\n\nsys.exit(0)\ntools = backend(\"tools\")\n")],
    ExitCode::Config,
    &["definition `backend.py` ended before its document was written"],
)]
#[case::python_declaring_no_backend(
    &[("backend.py", "from zirbana import daemon\n\nfirst = daemon(\"first\", command=[\"first\"])\n")],
    ExitCode::Config,
    &["`backend.py` declares no backend: no module-level value is one `backend(...)` returned", FAILED_PYTHON],
)]
#[case::python_declaring_two_backends(
    &[("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\nshops = backend(\"shops\")\n")],
    ExitCode::Config,
    &["`backend.py` declares 2 backends", "`tools`", "`shops`", FAILED_PYTHON],
)]
#[case::python_declaring_two_backends_of_one_name(
    &[("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\nshops = backend(\"tools\")\n")],
    ExitCode::Config,
    &["`backend.py` declares 2 backends", "`tools`", "`shops`", FAILED_PYTHON],
)]
#[case::python_declaring_a_backend_no_builder_returned(
    &[("backend.py", "tools = {\"schema\": \"<version>\", \"backend\": \"tools\"}\n")],
    ExitCode::Config,
    &["`backend.py` declares no backend", FAILED_PYTHON],
)]
#[case::python_declaring_a_backend_json_cannot_hold(
    &[("backend.py", "from zirbana import backend, container\n\ntools = backend(\"tools\", local={\"containers\": [container(\"a\", image=\"<image>\", keep={\"attempts\": float(\"nan\")})]})\n")],
    ExitCode::Config,
    &["`backend.py` declares a backend JSON cannot hold: ", FAILED_PYTHON],
)]
#[case::python_document_already_in_its_folder(
    &[("backend.py", "import os\nfrom zirbana import backend\n\nopen(os.path.join(os.environ[\"ZIRBANA_OUTDIR\"], \"document.json\"), \"x\").close()\ntools = backend(\"tools\")\n")],
    ExitCode::Config,
    &["FileExistsError", FAILED_PYTHON],
)]
#[case::python_field_of_the_record_of_its_backend(
    &[("backend.py", "from zirbana import backend\n\ntools = backend(\"Tools\")\n")],
    ExitCode::DataErr,
    &["refuses, written at backend.py:3: backend: "],
)]
#[case::python_field_of_a_record_a_builder_returned(
    &[("backend.py", concat!(
        "from zirbana import backend, daemon\nfirst = daemon(\"first\", command=[\"first\"])\nsecond = daemon(\"Second\", command=[\"second\"])\n",
        "tools = backend(\"tools\", local={\"daemons\": [first, second]})\n",
    ))],
    ExitCode::DataErr,
    &["refuses, written at backend.py:3: local.daemons[1].id: "],
)]
#[case::python_field_the_writer_passed_beside_records_of_builders(
    &[("backend.py", concat!(
        "from zirbana import backend, daemon\nfirst = daemon(\"first\", command=[\"first\"])\n",
        "tools = backend(\"tools\", local={\"daemons\": [first, {\"id\": \"daemon:Second\", \"command\": [\"second\"]}]})\n",
    ))],
    ExitCode::DataErr,
    &["refuses, written at backend.py:3: local.daemons[1].id: "],
)]
#[case::python_field_of_a_record_built_in_another_module_of_the_writer(
    &[
        ("part.py", "from zirbana import daemon\nsecond = daemon(\"Second\", command=[\"second\"])\n"),
        ("backend.py", "from zirbana import backend\nfrom part import second\ntools = backend(\"tools\", local={\"daemons\": [second]})\n"),
    ],
    ExitCode::DataErr,
    &["refuses, written at part.py:2: local.daemons[0].id: "],
)]
#[case::python_rule_across_records_of_builders(
    &[("backend.py", concat!(
        "from zirbana import backend, daemon\nfirst = daemon(\"api\", command=[\"a\"])\nsecond = daemon(\"api\", command=[\"b\"])\n",
        "tools = backend(\"tools\", local={\"daemons\": [first, second]})\n",
    ))],
    ExitCode::DataErr,
    &["refuses, written at backend.py:3: ", "`daemon:api`"],
)]
fn definition_at_fault_exits_its_status_and_names_the_fault(#[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert_named_in_order(&stderr, named);
    Ok(())
}

/// What a run leaves on disk once it ends: no file in the temporary folder, where the folder the engine named in `ZIRBANA_OUTDIR` was made, with whatever the
/// definition wrote into it, and in the definition's folder no file beside its own, where Python writes the bytecode of each module it imports.
#[rstest]
#[case::document(&[("backend.ts", DOCUMENT)], ExitCode::Ok)]
#[case::python_document_from_a_module_of_its_own(
    &[("part.py", "from zirbana import backend\n\ntools = backend(\"tools\")\n"), ("backend.py", "from part import tools\n")],
    ExitCode::Ok,
)]
#[case::refused(&[("backend.py", "from zirbana import backend\n\ntools = backend(\"Tools\")\n")], ExitCode::DataErr)]
#[case::killed_after_writing_into_its_folder(
    &[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync(`${process.env.ZIRBANA_OUTDIR}/kept`, ""); process.kill(process.pid, "SIGKILL");"#)],
    ExitCode::Config,
)]
#[case::python_killed_after_writing_into_its_folder(
    &[("backend.py", "import os, signal\n\nopen(os.path.join(os.environ[\"ZIRBANA_OUTDIR\"], \"kept\"), \"x\").close()\nos.kill(os.getpid(), signal.SIGKILL)\n")],
    ExitCode::Config,
)]
fn run_leaves_no_file_behind(#[case] files: &[(&str, &str)], #[case] status: ExitCode) -> io::Result<()> {
    let (root, temporary) = (folder(files)?, TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?);
    let output = engine(root.path(), &["emit"])?.env("TMPDIR", temporary.path()).output()?;
    let held = |folder: &Path| fs_err::read_dir(folder)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<BTreeSet<_>>>();
    assert_eq!(
        (ExitCode::try_from(output.status), held(temporary.path())?, held(root.path())?),
        (Ok(status), BTreeSet::new(), files.iter().map(|(file, _)| OsString::from(file)).collect()),
        "status, an empty temporary folder, and the definition's folder as it was: {}",
        String::from_utf8_lossy(&output.stderr)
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
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert_named_in_order(&stderr, named);
    Ok(())
}

/// A runtime on `PATH` that cannot start, or one that writes the document itself in place of the runner, under a `PATH` of the folder alone.
#[rstest]
#[case::node_absent_from_path("backend.ts", &[], ExitCode::Unavailable, &["could not start node: "])]
#[case::node_not_executable("backend.ts", &[("node", "#!/bin/sh\n", 0o644)], ExitCode::Unavailable, &["could not start node: "])]
#[case::python_absent_from_path("backend.py", &[], ExitCode::Unavailable, &["could not start python3: "])]
#[case::python_not_executable("backend.py", &[("python3", "#!/bin/sh\n", 0o644)], ExitCode::Unavailable, &["could not start python3: "])]
// A runtime that writes no map of where its records were written, or one no list of sites spells whole, gets the refusal's sentence alone
// (`ARCHITECTURE.md` section 04.2).
#[case::runtime_writing_no_map(
    "backend.ts",
    &[("node", "#!/bin/sh\nprintf '%s' '{\"schema\":\"<version>\",\"backend\":\"Tools\"}' > \"$ZIRBANA_OUTDIR/document.json\"\n", 0o755)],
    ExitCode::DataErr,
    &["this engine refuses: backend: "],
)]
#[case::runtime_writing_a_map_of_no_sites(
    "backend.ts",
    &[(
        "node",
        concat!(
            "#!/bin/sh\nprintf '%s' '{\"schema\":\"<version>\",\"backend\":\"Tools\"}' > \"$ZIRBANA_OUTDIR/document.json\"\n",
            "printf '%s' '[[[], \"backend.ts\", 0]]' > \"$ZIRBANA_OUTDIR/written.json\"\n",
        ),
        0o755,
    )],
    ExitCode::DataErr,
    &["this engine refuses: backend: "],
)]
#[case::runtime_writing_a_map_with_text_after_it(
    "backend.ts",
    &[(
        "node",
        concat!(
            "#!/bin/sh\nprintf '%s' '{\"schema\":\"<version>\",\"backend\":\"Tools\"}' > \"$ZIRBANA_OUTDIR/document.json\"\n",
            "printf '%s' '[[[], \"backend.ts\", 3]] []' > \"$ZIRBANA_OUTDIR/written.json\"\n",
        ),
        0o755,
    )],
    ExitCode::DataErr,
    &["this engine refuses: backend: "],
)]
fn runtime_on_path_exits_its_status_and_names_the_fault(#[case] file: &str, #[case] programs: &[(&str, &str, u32)], #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(&[(file, DOCUMENT)])?;
    programs.iter().try_for_each(|(program, script, mode)| {
        fs_err::write(root.path().join(program), script.replace("<version>", VERSION))?;
        fs_err::set_permissions(root.path().join(program), Permissions::from_mode(*mode))
    })?;
    let output = Command::new(env!("CARGO_BIN_EXE_zirbana")).arg("emit").current_dir(root.path()).env("PATH", ".").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert_named_in_order(&stderr, named);
    Ok(())
}

/// The runner of each language, run by hand with no folder or no definition named, ends before it reads the definition, naming what it lacks.
#[rstest]
#[case::typescript_with_no_folder("node", &["--input-type=module", "--eval", r#"await import("zirbana/definition")"#, "backend.ts"], &[], "ZIRBANA_OUTDIR names no folder")]
#[case::python_with_no_folder("python3", &["-m", "zirbana.definition", "backend.py"], &[], "ZIRBANA_OUTDIR names no folder")]
#[case::typescript_with_no_definition("node", &["--input-type=module", "--eval", r#"await import("zirbana/definition")"#], &[("ZIRBANA_OUTDIR", ".")], "no definition named")]
fn runner_run_by_hand_ends_naming_what_it_lacks(#[case] program: &str, #[case] arguments: &[&str], #[case] variables: &[(&str, &str)], #[case] named: &str) -> io::Result<()> {
    let root = folder(&[("backend.ts", DOCUMENT), ("backend.py", "from zirbana import backend\n\ntools = backend(\"tools\")\n")])?;
    let output = Command::new(program).args(arguments).current_dir(root.path()).env("PATH", path()?).env_remove("ZIRBANA_OUTDIR").envs(variables.iter().copied()).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((output.status.code(), output.stdout.as_slice()), (Some(1), b"".as_slice()), "status, and an empty stdout: {stderr}");
    assert_named_in_order(&stderr, &[named]);
    Ok(())
}

/// A definition reading stdin reads its end at once, where the engine's own stdin holds bytes (decision 517).
#[test]
fn definition_reading_stdin_reads_none_of_the_engines() -> io::Result<()> {
    let root = folder(&[("input", "held"), ("backend.ts", r#"import { readFileSync } from "node:fs"; export default { schema: "<version>", backend: readFileSync(0, "utf8") || "tools" };"#)])?;
    let output = engine(root.path(), &["emit"])?.stdin(fs_err::File::open(root.path().join("input"))?.into_file()).output()?;
    assert_eq!(printed(&output), (Ok(ExitCode::Ok), String::new(), Some(serde_json::json!({ "schema": VERSION, "backend": "tools" }))), "status, an empty stderr, and a document of no input");
    Ok(())
}

/// A caller's `PYTHONINSPECT`, which reports the runner's own exit after a throw, leaves the report of a failing definition as `python backend.py` prints
/// it (decision 518).
#[test]
fn python_definition_failing_under_inspect_reports_its_throw_alone() -> io::Result<()> {
    let root = folder(&[("backend.py", "raise RuntimeError(\"definition broke\")\n")])?;
    let output = engine(root.path(), &["emit"])?.env("PYTHONINSPECT", "1").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), stderr.matches("Traceback").count(), stderr.contains("SystemExit")),
        (Ok(ExitCode::Config), 1, false),
        "status, one traceback, and no exit of the runner: {stderr}"
    );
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
    let output = engine(root.path(), arguments)?.stdout(writer).output()?;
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
    let output = engine(root.path(), arguments)?.stderr(writer).output()?;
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
#[case::failure(r#"exec "$0" emit 2> out"#, &[])]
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
    assert_named_in_order(&stderr, named);
    Ok(())
}

// --- [RESOURCES]

/// A backend of one TypeScript app with a database, a secret, and a plain setting, its folder `apps/shop` (`SHAPE.md` section 03.3).
const SHOP: &str = r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:shop", source: { node: { folder: "./apps/shop" } },
    needs: { db: { postgres: { extensions: ["vector"] } } }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#;

/// `SHAPE.md` sections 04 and 05.1, decision 471: a command that starts from the definition writes each app's file where the app's configs place
/// it, in a folder that ignores itself, readable as a file `fs::write` makes is, naming one variable per property of each need and one per setting;
/// a second run writes nothing, and a run after the file changed writes it again (`SHAPE.md` section 05.1: stale until the next command).
#[test]
fn definition_run_writes_the_file_its_typescript_app_reads_where_its_configs_place_it() -> io::Result<()> {
    let root = folder(&[("backend.ts", SHOP)])?;
    fs_err::create_dir_all(root.path().join("apps/shop"))?;
    fs_err::write(root.path().join("apps/shop/tsconfig.json"), r#"{ "compilerOptions": { "rootDir": "src" } } // the app's own"#)?;
    let output = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "emit: {}", String::from_utf8_lossy(&output.stderr));
    let within = root.path().join("apps/shop/src/zirbana");
    assert_eq!(fs_err::read_to_string(within.join(".gitignore"))?, "*\n", "SHAPE 05.1: the folder ignores itself");
    let file = fs_err::read_to_string(within.join("resources.ts"))?;
    // Each property of a `postgres` request and each setting, as SHAPE 05.1 names its variable, and the request in its document form.
    let named = [
        "ZIRBANA_DB_HOST",
        "ZIRBANA_DB_PORT",
        "ZIRBANA_DB_USER",
        "ZIRBANA_DB_PASSWORD",
        "ZIRBANA_DB_DATABASE",
        "ZIRBANA_DB_URL",
        "ZIRBANA_DB_POOL_URL",
        "ZIRBANA_DB_READ_URL",
        "ZIRBANA_DB_TLS",
        "ZIRBANA_LOG_LEVEL",
        "ZIRBANA_STRIPE_KEY",
    ];
    let absent = named.into_iter().filter(|variable| !file.contains(&format!("\"{variable}\""))).collect::<Vec<_>>();
    assert_eq!(absent, Vec::<&str>::new(), "SHAPE 05.1: each variable the app's code reads, in {file}");
    assert!(file.contains(r#"{"postgres":{"extensions":["vector"]}}"#), "decision 471: the request of `db` in its document form, which a fixture takes, in {file}");
    // A file the process writes as any program does, whose mode the umask alone narrows.
    fs_err::write(root.path().join("probe"), "")?;
    let mode = |path: &Path| fs_err::metadata(path).map(|metadata| metadata.permissions().mode() & 0o777);
    assert_eq!(mode(&within.join("resources.ts"))?, mode(&root.path().join("probe"))?, "the file reads for every user a file `fs::write` makes reads for");
    let written = fs_err::metadata(within.join("resources.ts"))?.modified()?;
    let again = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(again.status), Ok(ExitCode::Ok), "a second emit: {}", String::from_utf8_lossy(&again.stderr));
    assert_eq!(fs_err::metadata(within.join("resources.ts"))?.modified()?, written, "a file whose bytes hold is not written again");
    fs_err::write(within.join("resources.ts"), "// edited\n")?;
    let stale = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(stale.status), Ok(ExitCode::Ok), "an emit over an edited file: {}", String::from_utf8_lossy(&stale.stderr));
    assert_eq!(fs_err::read_to_string(within.join("resources.ts"))?, file, "a file whose bytes differ is written again");
    Ok(())
}

/// A config the writer cannot place the file under ends the command as a refused input, naming the app and the config (decision 344), and an app
/// whose folder this directory lacks takes no file and stops no command.
#[rstest]
#[case::config_extending_a_package(Some(r#"{ "extends": "@tsconfig/node26/tsconfig.json" }"#), ExitCode::DataErr, &["app `shop`", "@tsconfig/node26/tsconfig.json"])]
#[case::no_folder_of_the_app(None, ExitCode::Ok, &[])]
fn app_file_is_refused_by_its_config_and_left_out_with_no_folder(#[case] config: Option<&str>, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(&[("backend.ts", SHOP)])?;
    if let Some(config) = config {
        fs_err::create_dir_all(root.path().join("apps/shop"))?;
        fs_err::write(root.path().join("apps/shop/tsconfig.json"), config)?;
    }
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ExitCode::try_from(output.status), Ok(status), "emit: {stderr}");
    assert_named_in_order(&stderr, named);
    assert!(!fs_err::exists(root.path().join("apps/shop/zirbana"))? && !fs_err::exists(root.path().join("apps/shop/src"))?, "no file is written");
    Ok(())
}

/// A backend of one .NET app with a database, a secret, and a plain setting, its project file `apps/api/Api.csproj` (`SHAPE.md` section 03.3).
const API: &str = r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:api", source: { dotnet: { project: "./apps/api/Api.csproj" } },
    needs: { db: { postgres: { extensions: ["vector"] } } }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#;

/// `SHAPE.md` section 05.1, decisions 295 and 346: a command that starts from the definition writes the C# file beside the app's project file, in a
/// folder that ignores itself, in the namespace of the project, naming one variable per property of each need and one per setting, and a second run
/// writes nothing.
#[test]
fn definition_run_writes_the_file_its_dotnet_app_compiles_beside_its_project_file() -> io::Result<()> {
    let root = folder(&[("backend.ts", API)])?;
    fs_err::create_dir_all(root.path().join("apps/api"))?;
    fs_err::write(root.path().join("apps/api/Api.csproj"), r#"<Project Sdk="Microsoft.NET.Sdk.Web" />"#)?;
    let output = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "emit: {}", String::from_utf8_lossy(&output.stderr));
    let within = root.path().join("apps/api/zirbana");
    assert_eq!(fs_err::read_to_string(within.join(".gitignore"))?, "*\n", "SHAPE 05.1: the folder ignores itself");
    let file = fs_err::read_to_string(within.join("Zirbana.g.cs"))?;
    let named = [
        "ZIRBANA_DB_HOST",
        "ZIRBANA_DB_PORT",
        "ZIRBANA_DB_USER",
        "ZIRBANA_DB_PASSWORD",
        "ZIRBANA_DB_DATABASE",
        "ZIRBANA_DB_URL",
        "ZIRBANA_DB_POOL_URL",
        "ZIRBANA_DB_READ_URL",
        "ZIRBANA_DB_TLS",
        "ZIRBANA_LOG_LEVEL",
        "ZIRBANA_STRIPE_KEY",
    ];
    let absent = named.into_iter().filter(|variable| !file.contains(&format!("\"{variable}\""))).collect::<Vec<_>>();
    assert_eq!(absent, Vec::<&str>::new(), "SHAPE 05.1: each variable the app's code reads, in {file}");
    assert!(file.contains("\nnamespace Api;\n"), "decision 295: the namespace its project file names, in {file}");
    assert!(file.contains(r#"public const string Db = "{\"postgres\":{\"extensions\":[\"vector\"]}}";"#), "decision 471: the request of `db` in its document form, in {file}");
    let written = fs_err::metadata(within.join("Zirbana.g.cs"))?.modified()?;
    let again = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(again.status), Ok(ExitCode::Ok), "a second emit: {}", String::from_utf8_lossy(&again.stderr));
    assert_eq!(fs_err::metadata(within.join("Zirbana.g.cs"))?.modified()?, written, "a file whose bytes hold is not written again");
    Ok(())
}

/// A key one language's file of an app cannot spell, a member C#'s `Resources` declares already, ends the command as a refused document, naming it,
/// whatever the app's language, and an app whose project file this directory lacks, or whose project is F#'s, takes no file and stops no command.
#[rstest]
#[case::key_one_language_spells_no_field_by("load", Some("apps/api/Api.csproj"), ExitCode::DataErr, &["`load` is not a key"])]
#[case::no_project_file("logLevel", None, ExitCode::Ok, &[])]
#[case::project_of_fsharp("logLevel", Some("apps/api/Api.fsproj"), ExitCode::Ok, &[])]
fn dotnet_app_file_is_refused_by_a_key_and_left_out_with_no_csharp_project(#[case] key: &str, #[case] project: Option<&str>, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(&[("backend.ts", &API.replace("logLevel", key).replace("Api.csproj", project.and_then(|project| Path::new(project).file_name()?.to_str()).unwrap_or("Api.csproj")))])?;
    fs_err::create_dir_all(root.path().join("apps/api"))?;
    if let Some(project) = project {
        fs_err::write(root.path().join(project), r#"<Project Sdk="Microsoft.NET.Sdk.Web" />"#)?;
    }
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ExitCode::try_from(output.status), Ok(status), "emit: {stderr}");
    assert_named_in_order(&stderr, named);
    assert!(!fs_err::exists(root.path().join("apps/api/zirbana"))?, "no file is written");
    Ok(())
}

/// A backend of one Python app with a database, a queue, a secret, and a plain setting, its folder `apps/ingest` (`SHAPE.md` section 03.3).
const INGEST: &str = r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:ingest", source: { python: { folder: "./apps/ingest" } },
    needs: { db: { postgres: { extensions: ["vector"] } }, jobs: "queue" }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#;

/// `SHAPE.md` sections 05.1 and 07.2, decisions 344 and 497: a command that starts from the definition writes the Python file inside the package
/// the app's `pyproject.toml` names, under `src` where `uv init --package` puts it and at the app's root where `uv init --app` leaves none, in a
/// folder that ignores itself, and app code imports it as `<package>.zirbana` and reads each value with no secret in its printed form.
#[rstest]
#[case::package_under_src(&["apps/ingest/src/ingest/__init__.py"], "apps/ingest/src")]
#[case::app_with_no_package(&[], "apps/ingest")]
fn definition_run_writes_the_file_its_python_app_imports_inside_its_package(#[case] folders: &[&str], #[case] imported: &str) -> io::Result<()> {
    let root = folder(&[("backend.ts", INGEST)])?;
    fs_err::create_dir_all(root.path().join("apps/ingest"))?;
    fs_err::write(root.path().join("apps/ingest/pyproject.toml"), "[project]\nname = \"ingest\"\nversion = \"0.1.0\"\n")?;
    laid(root.path(), folders.iter().map(|marker| (*marker, "")))?;
    let output = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "emit: {}", String::from_utf8_lossy(&output.stderr));
    let within = root.path().join(imported).join("ingest/zirbana");
    assert_eq!(fs_err::read_to_string(within.join(".gitignore"))?, "*\n", "SHAPE 05.1: the folder ignores itself");
    let variables = [
        ("ZIRBANA_DB_HOST", "127.0.0.1"),
        ("ZIRBANA_DB_PORT", "5432"),
        ("ZIRBANA_DB_USER", "ingest_db"),
        ("ZIRBANA_DB_PASSWORD", "hush-db"),
        ("ZIRBANA_DB_DATABASE", "ingest_db"),
        ("ZIRBANA_DB_URL", "postgresql://ingest_db:hush-db@127.0.0.1:5432/ingest_db"),
        ("ZIRBANA_DB_POOL_URL", "postgresql://ingest_db:hush-db@127.0.0.1:6432/ingest_db"),
        ("ZIRBANA_DB_READ_URL", "postgresql://ingest_db_read:hush-db-read@127.0.0.1:5432/ingest_db"),
        ("ZIRBANA_DB_TLS", "false"),
        ("ZIRBANA_JOBS_STORE", "postgres"),
        ("ZIRBANA_JOBS_URL", "postgresql://j:hush-jobs@127.0.0.1:5432/queue"),
        ("ZIRBANA_JOBS_NAME", "ingest_jobs"),
        ("ZIRBANA_JOBS_TLS", "true"),
        ("ZIRBANA_LOG_LEVEL", "info"),
        ("ZIRBANA_STRIPE_KEY", "sk_test_hush"),
    ];
    let read = "from ingest.zirbana import fixtures, resources\nr = resources()\nprint(r, r.db.pool_url, r.stripe_key, fixtures.db.request)";
    let ran = Command::new("python3").args(["-c", read]).current_dir(root.path().join(imported)).env("PATH", path()?).envs(variables).output()?;
    let want = concat!(
        "Resources(db=RelationalDatabase(host='127.0.0.1', port=5432, user='ingest_db', database='ingest_db', tls=False), ",
        "jobs=Queue(store='postgres', name='ingest_jobs', tls=True), log_level='info') ",
        "postgresql://ingest_db:hush-db@127.0.0.1:6432/ingest_db sk_test_hush {\"postgres\":{\"extensions\":[\"vector\"]}}\n",
    );
    assert_eq!((String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr)), (want.into(), "".into()), "decisions 497 and 500: `from <package>.zirbana import resources`");
    Ok(())
}

/// A `pyproject.toml` the writer cannot place the file by ends the command as a refused input, naming the app and that file (decision 344).
#[rstest]
#[case::no_project_file(None)]
#[case::project_with_no_name(Some("[project]\nversion = \"0.1.0\"\n"))]
fn python_app_file_is_refused_by_its_project_file(#[case] pyproject: Option<&str>) -> io::Result<()> {
    let root = folder(&[("backend.ts", INGEST)])?;
    fs_err::create_dir_all(root.path().join("apps/ingest"))?;
    pyproject.map(|text| fs_err::write(root.path().join("apps/ingest/pyproject.toml"), text)).transpose()?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::DataErr), "emit: {stderr}");
    assert_named_in_order(&stderr, &["app `ingest`", "apps/ingest/pyproject.toml"]);
    assert!(!fs_err::exists(root.path().join("apps/ingest/ingest"))?, "no file is written");
    Ok(())
}

/// A backend of one Rust app with a database, a secret, and a plain setting, its folder `apps/tiler`, its source stating the binary `bin` where
/// `<bin>` is replaced (`SHAPE.md` section 03.3).
const TILER: &str = r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:tiler", source: { rust: { folder: "./apps/tiler"<bin> } },
    needs: { db: { postgres: { extensions: ["vector"] } } }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#;

/// The manifest of package `tiler`, a workspace of its own, under the lints decision 499 names an app's module passing, beside `<more>`.
const MANIFEST: &str = r#"[workspace]

[package]
name = "tiler"
version = "0.1.0"
edition = "2024"
<more>
[lints.rust]
missing_docs = "deny"
warnings = "deny"

[lints.clippy]
allow_attributes_without_reason = "deny"
nursery = { level = "deny", priority = -1 }
pedantic = { level = "deny", priority = -1 }
"#;

/// Writes each of `files`, a path under `folder` and its text, with each folder it sits in.
fn laid<'file>(folder: &Path, files: impl IntoIterator<Item = (&'file str, &'file str)>) -> io::Result<()> {
    files.into_iter().try_for_each(|(file, text)| {
        let path = folder.join(file);
        fs_err::create_dir_all(path.parent().unwrap_or(folder))?;
        fs_err::write(path, text)
    })
}

/// A definition of app `tiler` in a fresh directory, beside each of `files` under `apps/tiler`, its manifest stating `more`.
fn tiler(bin: Option<&str>, more: &str, files: &[(&str, &str)]) -> io::Result<TempDir> {
    let stated = match bin {
        Some(bin) => TILER.replace("<bin>", &format!(r#", bin: "{bin}""#)),
        None => TILER.replace("<bin>", ""),
    };
    let root = folder(&[("backend.ts", &stated)])?;
    let manifest = MANIFEST.replace("<more>", more);
    laid(&root.path().join("apps/tiler"), iter::once(("Cargo.toml", manifest.as_str())).chain(files.iter().copied()))?;
    Ok(root)
}

/// `SHAPE.md` section 05.1, decisions 344, 347, and 499: a command that starts from the definition writes `backend/mod.rs` beside the root of the app's
/// library, in a folder that ignores itself, which the app's binary and its integration tests reach, and which passes `cargo fmt --check` under
/// `#[rustfmt::skip]` and `clippy` under `-D warnings`, `missing_docs`, `pedantic`, and `nursery` on Rust's newest stable release, its binary failing at
/// its first line, naming every variable unset and one that is no UTF-8, as `main` prints `Unset`.
#[test]
fn definition_run_writes_the_module_its_rust_app_builds_beside_its_library_root() -> io::Result<()> {
    let files = [
        ("src/lib.rs", "//! Tiles.\n#[rustfmt::skip] pub mod backend;\n"),
        ("src/main.rs", "//! Serves tiles.\nfn main() -> Result<(), tiler::backend::Unset> {\n    tiler::backend::resources().map(drop)\n}\n"),
        ("tests/fixture.rs", "//! Reads a fixture's request.\n#[test]\nfn request() {\n    assert!(tiler::backend::fixtures::DB.contains(\"vector\"), \"`db`\");\n}\n"),
    ];
    let root = tiler(None, "", &files)?;
    let output = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "emit: {}", String::from_utf8_lossy(&output.stderr));
    let within = root.path().join("apps/tiler/src/backend");
    assert_eq!(fs_err::read_to_string(within.join(".gitignore"))?, "*\n", "SHAPE 05.1: the folder ignores itself");
    let module = fs_err::read_to_string(within.join("mod.rs"))?;
    // `cargo` of Rust's newest stable release in the app, as a consumer's app builds, with none of this test's toolchain or flags.
    let cargo = |folder: &Path, arguments: &[&str]| {
        let mut command = Command::new("rustup");
        command.args(["run", "stable", "cargo"]).args(arguments).current_dir(folder);
        for variable in ["RUSTUP_TOOLCHAIN", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
            command.env_remove(variable);
        }
        command
    };
    // The app copied outside this repository, whose `.cargo/config.toml` names this toolchain's unstable settings.
    let app = TempDir::new()?;
    let manifest = MANIFEST.replace("<more>", "");
    laid(app.path(), iter::once(("Cargo.toml", manifest.as_str())).chain(files).chain([("src/backend/mod.rs", module.as_str())]))?;
    for checked in [&["fmt", "--check"][..], &["clippy", "--all-targets", "--offline", "--quiet"], &["test", "--offline", "--quiet"]] {
        let built = cargo(app.path(), checked).output()?;
        assert!(built.status.success(), "decision 499: `cargo {}` of the app: {}{}", checked.join(" "), String::from_utf8_lossy(&built.stdout), String::from_utf8_lossy(&built.stderr));
    }
    let ran = cargo(app.path(), &["run", "--offline", "--quiet"]).env("ZIRBANA_LOG_LEVEL", OsStr::from_bytes(b"in\xFFfo")).output()?;
    let unset = ["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL", "READ_URL", "TLS"].map(|property| format!("ZIRBANA_DB_{property} is not set")).join(", ");
    let malformed = "ZIRBANA_LOG_LEVEL holds \"in\u{FFFD}fo\", not UTF-8 text";
    let want = format!("Error: app tiler cannot read its resources: {unset}, {malformed}, ZIRBANA_STRIPE_KEY is not set: start it with `zirbana exec tiler -- <command>`\n");
    assert_eq!((ran.status.code(), String::from_utf8_lossy(&ran.stderr).into_owned()), (Some(1), want), "decisions 297 and 499: `main` prints `Unset` as its sentence");
    Ok(())
}

/// A binary's root file at `src/main.rs`, and another at `src/bin/import.rs`, each a `main` alone.
const MAIN: (&str, &str) = ("src/main.rs", "fn main() {}\n");
const IMPORT: (&str, &str) = ("src/bin/import.rs", "fn main() {}\n");

/// Decision 347: the module sits beside the root of the library where the package holds one, or else of the binary its source's `bin` names, or else
/// of the one `cargo run` picks, its `default-run` or its one binary.
#[rstest]
#[case::binary_alone(None, "", &[MAIN], "src/backend/mod.rs")]
#[case::binary_bin_names(Some("import"), "", &[MAIN, IMPORT], "src/bin/backend/mod.rs")]
#[case::binary_default_run_names(None, "default-run = \"import\"\n", &[MAIN, IMPORT], "src/bin/backend/mod.rs")]
#[case::library_over_the_binary_bin_names(Some("import"), "[lib]\npath = \"src/core/lib.rs\"\n", &[("src/core/lib.rs", ""), IMPORT], "src/core/backend/mod.rs")]
#[case::folder_the_engine_wrote(None, "", &[MAIN, ("src/backend/.gitignore", "*\n"), ("src/backend/mod.rs", "// stale\n")], "src/backend/mod.rs")]
fn rust_module_sits_beside_the_root_its_package_reads_it_from(#[case] bin: Option<&str>, #[case] more: &str, #[case] files: &[(&str, &str)], #[case] module: &str) -> io::Result<()> {
    let root = tiler(bin, more, files)?;
    let output = engine(root.path(), &["emit"])?.output()?;
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "emit: {}", String::from_utf8_lossy(&output.stderr));
    let written = fs_err::read_to_string(root.path().join("apps/tiler").join(module))?;
    assert!(written.starts_with("// Generated by zirbana from the declaration of app `tiler`"), "decision 347: the module at `{module}`: {written}");
    Ok(())
}

/// Decision 499: a package, a dependency, or a module of the crate root holding the name `backend` is refused before the file is written, naming it,
/// as a package with no root the module can sit beside is.
#[rstest]
#[case::package_named_backend("[package]\nname = \"tiler\"", "[package]\nname = \"backend\"", None, &[MAIN], &["app `tiler`", "its package takes the name `backend`"])]
#[case::dependency_named_backend("[lints.rust]", "[dependencies]\nbackend = \"1\"\n\n[lints.rust]", None, &[MAIN], &["app `tiler`", "its dependency `backend`"])]
#[case::dependency_renamed_backend("[lints.rust]", "[dependencies]\nbackend = { package = \"tiles\", version = \"1\" }\n\n[lints.rust]", None, &[MAIN], &["app `tiler`", "its dependency `tiles`"])]
#[case::module_file_of_its_own("", "", None, &[("src/main.rs", "mod backend;\nfn main() {}\n"), ("src/backend.rs", "")], &["app `tiler`", "src/backend.rs`"])]
#[case::module_folder_of_its_own("", "", None, &[("src/main.rs", "mod backend;\nfn main() {}\n"), ("src/backend/mod.rs", "")], &["app `tiler`", "src/backend`"])]
#[case::binaries_and_none_named("", "", None, &[MAIN, IMPORT], &["app `tiler`", "no one binary, which `bin` must name"])]
#[case::bin_naming_no_binary("", "", Some("tiles"), &[MAIN], &["app `tiler`", "no binary `tiles`"])]
fn rust_module_is_refused_where_its_package_cannot_hold_it(#[case] from: &str, #[case] to: &str, #[case] bin: Option<&str>, #[case] files: &[(&str, &str)], #[case] named: &[&str]) -> io::Result<()> {
    let root = tiler(bin, "", files)?;
    let manifest = root.path().join("apps/tiler/Cargo.toml");
    fs_err::write(&manifest, fs_err::read_to_string(&manifest)?.replacen(from, to, 1))?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::DataErr), "emit: {stderr}");
    assert_named_in_order(&stderr, named);
    for file in ["src/backend/.gitignore", "src/bin/backend/.gitignore"] {
        assert!(!fs_err::exists(root.path().join("apps/tiler").join(file))?, "no file is written, `{file}` among them");
    }
    Ok(())
}

#[test]
fn rust_app_folder_with_no_manifest_is_no_input_naming_it() -> io::Result<()> {
    let root = folder(&[("backend.ts", &TILER.replace("<bin>", ""))])?;
    fs_err::create_dir_all(root.path().join("apps/tiler/src"))?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::NoInput), "emit: {stderr}");
    assert_named_in_order(&stderr, &["apps/tiler/Cargo.toml"]);
    Ok(())
}
