use core::iter;
use core::ops::ControlFlow;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::Permissions;
use std::io::{self, BufRead as _, BufReader, ErrorKind, Read as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use zirbana_document::read;

// --- [CONSTANTS] -----------------------------------------------------------------------

macro_rules! cargo {
    ($more:literal) => {
        concat!("[workspace]\n\n[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n", $more)
    };
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DOCUMENT: &str = r#"export default { schema: "<version>", backend: "tools" };"#;
const PYTHON: &str = "from zirbana import backend\n\ntools = backend(\"tools\")\n";
const FAILED: &str = "definition `backend.ts` failed: ";
const FAILED_PYTHON: &str = "definition `backend.py` failed: ";
const UNDECLARED: &str = "`backend.ts` declares no backend: it has no default export, or one JSON cannot hold";
const NODE: &str = r#"{ node: { folder: "./apps/shop" } }"#;
const DOTNET: &str = r#"{ dotnet: { project: "./apps/api/Api.csproj" } }"#;
const PYTHON_APP: &str = r#"{ python: { folder: "./apps/ingest" } }"#;
const PYPROJECT: (&str, &str) = ("apps/ingest/pyproject.toml", "[project]\nname = \"ingest\"\nversion = \"0.1.0\"\n");
const RUST: &str = r#"{ rust: { folder: "./apps/tiler" } }"#;
const RUST_IMPORT: &str = r#"{ rust: { folder: "./apps/tiler", bin: "import" } }"#;
const MAIN: (&str, &str) = ("apps/tiler/src/main.rs", "fn main() {}\n");
const IMPORT: (&str, &str) = ("apps/tiler/src/bin/import.rs", "fn main() {}\n");
const OWN_MODULE: (&str, &str) = ("apps/tiler/src/main.rs", "mod backend;\nfn main() {}\n");

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("a document reads as no JSON")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn folder(files: &[(&str, &str)]) -> io::Result<TempDir> {
    let root = TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?;
    files.iter().try_for_each(|(file, text)| {
        let path = root.path().join(file);
        fs_err::create_dir_all(path.parent().unwrap_or_else(|| root.path()))?;
        fs_err::write(path, text.replace("<version>", VERSION))
    })?;
    Ok(root)
}

#[expect(clippy::disallowed_methods, reason = "The child's `PATH` extends the test's own, which no argument of a test harness parses")]
fn path() -> io::Result<OsString> {
    let python = fs_err::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../.venv/bin"))?;
    let caller = env::var_os("PATH");
    env::join_paths(iter::chain([python], caller.iter().flat_map(env::split_paths))).map_err(io::Error::other)
}

fn engine(root: &Path, arguments: &[&str]) -> io::Result<Command> {
    let mut command = Command::new(env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana"));
    command.args(arguments).current_dir(root).env("PATH", path()?).env("HOME", root).env_remove("ZIRBANA_LOG");
    Ok(command)
}

fn listed(folder: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let entries = fs_err::read_dir(folder)?.map(|entry| entry.map(|held| held.path())).collect::<io::Result<Vec<_>>>()?;
    entries.into_iter().try_fold(BTreeSet::new(), |mut held, entry| {
        held.extend(fs_err::symlink_metadata(&entry)?.is_dir().then(|| listed(&entry)).transpose()?.into_iter().flatten());
        held.insert(entry);
        Ok(held)
    })
}

fn app(source: &str) -> String {
    let fields = r#"needs: { db: { postgres: { extensions: ["vector"] } } }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" }"#;
    format!(r#"export default {{ schema: "<version>", backend: "tools", apps: [{{ id: "app:shop", source: {source}, {fields} }}] }};"#)
}

#[track_caller]
fn document(output: &Output) -> Result<Value, Failure> {
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "status: {}", String::from_utf8_lossy(&output.stderr));
    Ok(read(&output.stdout)?)
}

fn ordered<'parts>(stream: &str, parts: &'parts [&str]) -> &'parts [&'parts str] {
    let matched = parts.iter().enumerate().try_fold(stream, |rest, (index, part)| match rest.split_once(part) {
        Some((_, after)) => ControlFlow::Continue(after),
        None => ControlFlow::Break(parts.get(..index).unwrap_or_default()),
    });
    matched.break_value().unwrap_or(parts)
}

#[track_caller]
fn assert_failed(output: &Output, status: ExitCode, parts: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), ordered(&stderr, parts)),
        (Ok(status), b"".as_slice(), parts),
        "status, an empty stdout, and the parts stderr names in order: {stderr}"
    );
}

// --- [DOCUMENT]

#[rstest]
fn each_fixture_definition_prints_the_document_beside_it(#[files("fixtures/definitions/*/backend.*")] definition: PathBuf) -> Result<(), Failure> {
    let want = read::<Value>(fs_err::read_to_string(definition.with_file_name("document.json"))?.replace("<version>", VERSION).as_bytes())?;
    let root = folder(&[])?;
    fs_err::copy(&definition, root.path().join(definition.file_name().ok_or_else(|| io::Error::from(ErrorKind::InvalidInput))?))?;
    assert_eq!(document(&engine(root.path(), &["emit"])?.output()?)?, want, "the document of {}", definition.display());
    Ok(())
}

#[rstest]
#[case::typescript(
    &[
        ("package.json", "{}"),
        ("backend.ts", concat!(
            r#"import { writeSync } from "node:fs"; console.log("logging parts"); process.stdout.write("streaming parts\n"); writeSync(1, "writing parts\n"); "#,
            r#"process.emitWarning("unpinned parts"); export default { schema: "<version>", local: { daemons: [{ command: ["exporter"], id: "daemon:exporter" }] }, backend: "tools" };"#,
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
        "status, and stdout the document alone in the key order its runner wrote, which neither sorted keys nor the fields of `Document` follow: {stderr}"
    );
    assert_eq!(named.iter().copied().filter(|part| stderr.contains(part)).collect::<Vec<_>>(), named, "the parts stderr names: {stderr}");
    Ok(())
}

#[rstest]
#[case::typescript("backend.ts", DOCUMENT)]
#[case::python("backend.py", PYTHON)]
fn definition_changed_between_two_runs_prints_its_new_document(#[case] file: &str, #[case] definition: &str) -> Result<(), Failure> {
    let root = folder(&[(file, definition)])?;
    let first = document(&engine(root.path(), &["emit"])?.output()?)?;
    fs_err::write(root.path().join(file), definition.replace("<version>", VERSION).replace("tools", "shops"))?;
    let second = document(&engine(root.path(), &["emit"])?.output()?)?;
    let want = ["tools", "shops"].map(|backend| json!({ "schema": VERSION, "backend": backend }));
    assert_eq!([first, second], want, "the document of each run, the second at once after its definition changed by no byte of its length");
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
fn caller_setting_that_would_keep_the_runner_from_the_definition_leaves_the_run_as_written(#[case] files: &[(&str, &str)], #[case] setting: (&str, &str)) -> Result<(), Failure> {
    let root = folder(files)?;
    let printed = document(&engine(root.path(), &["emit"])?.env(setting.0, setting.1).output()?)?;
    assert_eq!(printed, json!({ "schema": VERSION, "backend": "tools" }), "the document of a definition importing a file beside it, under {setting:?}");
    Ok(())
}

#[rstest]
#[case::typescript_as_no_main_module(("backend.ts", r#"export default { schema: "<version>", backend: import.meta.main ? "main" : "tools" };"#), "tools")]
#[case::python_as_the_module_of_its_stem(("backend.py", "from zirbana import backend\n\ntools = backend(__name__)\n"), "backend")]
#[case::reading_stdin(("backend.ts", r#"import { readFileSync } from "node:fs"; export default { schema: "<version>", backend: readFileSync(0, "utf8") || "tools" };"#), "tools")]
#[case::leaving_a_timer_running(("backend.ts", r#"setInterval(() => {}, 1000); export default { schema: "<version>", backend: "tools" };"#), "tools")]
#[case::throwing_from_a_timer_after_its_module_evaluated(
    ("backend.ts", r#"setTimeout(() => { throw new Error("broke after its module evaluated"); }, 10); export default { schema: "<version>", backend: "tools" };"#),
    "tools",
)]
fn definition_prints_the_backend_its_module_evaluates_to(#[case] definition: (&str, &str), #[case] backend: &str) -> Result<(), Failure> {
    let root = folder(&[definition, ("input", "shops")])?;
    let output = engine(root.path(), &["emit"])?.stdin(fs_err::File::open(root.path().join("input"))?.into_file()).output()?;
    assert_eq!(document(&output)?, json!({ "schema": VERSION, "backend": backend }), "the backend as the module evaluated it, with the engine's stdin held from it");
    Ok(())
}

#[test]
fn runner_the_launcher_names_runs_a_definition_with_no_package_above_it() -> Result<(), Failure> {
    let runner = fs_err::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/../packages/javascript/zirbana/dist/definition.js"))?;
    let root = TempDir::new()?;
    fs_err::write(root.path().join("backend.ts"), DOCUMENT.replace("<version>", VERSION))?;
    let output = engine(root.path(), &["emit"])?.env("ZIRBANA_RUNNER", format!("file://{}", runner.display())).output()?;
    assert_eq!(document(&output)?, json!({ "schema": VERSION, "backend": "tools" }), "the document, from a folder no `node_modules` sits above");
    Ok(())
}

// --- [FAULTS]

#[rstest]
#[case::throwing(&[("backend.ts", r#"throw new Error("definition broke: no machines");"#)], ExitCode::Config, &["definition broke: no machines", FAILED])]
#[case::throwing_after_logs_past_the_pipe_buffer(
    &[("backend.ts", r#"console.log(`${"a".repeat(1 << 20)} logs end`); throw new Error("definition broke after its logs");"#)],
    ExitCode::Config,
    &["a logs end", "definition broke after its logs", FAILED],
)]
#[case::python_throwing_after_logs_past_the_pipe_buffer(
    &[("backend.py", "print(f\"{'a' * (1 << 20)} logs end\")\nraise RuntimeError(\"definition broke after its logs\")\n")],
    ExitCode::Config,
    &["a logs end", "definition broke after its logs", FAILED_PYTHON],
)]
#[case::throwing_after_writes_through_its_own_handle_on_stderr(
    &[(
        "backend.ts",
        r#"import { Socket } from "node:net"; new Socket({ fd: 2, readable: false }).write(`${"a".repeat(1 << 20)} writes end`); throw new Error("broke after its own writes");"#,
    )],
    ExitCode::Config,
    &["a writes end", "broke after its own writes", FAILED],
)]
#[case::leaving_a_rejection_unhandled_beside_its_document(
    &[("backend.ts", r#"Promise.reject(new Error("rejected beside its document")); export default { schema: "<version>", backend: "tools" };"#)],
    ExitCode::Config,
    &["rejected beside its document", FAILED],
)]
#[case::exiting_with_its_own_status_after_its_document(
    &[("backend.ts", r#"export default { schema: "<version>", backend: "tools" }; process.exitCode = 3;"#)],
    ExitCode::Config,
    &[FAILED, "exit status: 3"],
)]
#[case::killed_by_a_signal(&[("backend.ts", r#"process.kill(process.pid, "SIGKILL");"#)], ExitCode::Config, &[FAILED, "signal"])]
#[case::ending_before_its_document(
    &[("backend.ts", r#"process.exit(0); export default { schema: "<version>", backend: "tools" };"#)],
    ExitCode::Config,
    &["definition `backend.ts` ended before its document was written"],
)]
#[case::logging_a_document_with_no_default_export(
    &[("backend.ts", r#"console.log('{"schema":"<version>","backend":"tools"}'); export const part = 1;"#)],
    ExitCode::Config,
    &[r#""backend":"tools"}"#, UNDECLARED, FAILED],
)]
#[case::backend_json_cannot_hold(
    &[("backend.ts", r#"export default { schema: "<version>", backend: "tools", local: { docker: { cpus: NaN } } };"#)],
    ExitCode::Config,
    &[r#"`backend.ts` declares a backend JSON cannot hold: the value at `["local"]["docker"]["cpus"]` holds NaN"#, FAILED],
)]
#[case::python_backend_json_cannot_hold(
    &[("backend.py", concat!(
        "from zirbana import backend, container\n\n",
        "tools = backend(\"tools\", local={\"containers\": [container(\"a\", image=\"busybox:1.37.0\", keep={\"attempts\": float(\"nan\")})]})\n",
    ))],
    ExitCode::Config,
    &["`backend.py` declares a backend JSON cannot hold: ", FAILED_PYTHON],
)]
#[case::document_already_in_its_folder(
    &[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync(`${process.env.ZIRBANA_OUTDIR}/document.json`, "{}"); export default { schema: "<version>", backend: "tools" };"#)],
    ExitCode::Config,
    &["EEXIST", FAILED],
)]
#[case::document_the_engine_cannot_read(
    &[("backend.ts", r#"import { mkdirSync } from "node:fs"; mkdirSync(`${process.env.ZIRBANA_OUTDIR}/document.json`); process.exit(0);"#)],
    ExitCode::IoErr,
    &["document.json"],
)]
#[case::folder_holding_both_definitions(&[("backend.ts", DOCUMENT), ("backend.py", PYTHON)], ExitCode::Config, &["`backend.ts`", "`backend.py`"])]
fn definition_at_fault_exits_its_status_and_names_the_fault(#[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    assert_failed(&engine(root.path(), &["emit"])?.output()?, status, named);
    Ok(())
}

#[rstest]
#[case::default_export_null(&[("backend.ts", "export default null;")], &["this engine refuses: "])]
#[case::field_of_a_record_a_builder_returned(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"first\", { command: [\"first\"] });\n",
        "const second = daemon(\"Second\", { command: [\"second\"] });\nexport default backend(\"tools\", { local: { daemons: [first, second] } });\n",
    ))],
    &["refuses, written at backend.ts:3: local.daemons[1].id: "],
)]
#[case::field_the_writer_passed_beside_records_of_builders(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"first\", { command: [\"first\"] });\n",
        "export default backend(\"tools\", { local: { daemons: [first, { id: \"daemon:Second\", command: [\"second\"] }] } });\n",
    ))],
    &["refuses, written at backend.ts:3: local.daemons[1].id: "],
)]
#[case::rule_across_records_of_builders(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"api\", { command: [\"a\"] });\n",
        "const second = daemon(\"api\", { command: [\"b\"] });\nexport default backend(\"tools\", { local: { daemons: [first, second] } });\n",
    ))],
    &["refuses, written at backend.ts:3: ", "`daemon:api`"],
)]
#[case::rule_across_records_of_an_environment_whose_identity_local_also_holds(
    &[("backend.ts", concat!(
        "import { backend, container, environment } from \"zirbana\";\nconst here = container(\"web\", { image: \"busybox:1.37.0\" });\n",
        "const first = container(\"web\", { image: \"busybox:1.37.0\" });\nconst second = container(\"web\", { image: \"busybox:1.37.0\" });\n",
        "export default backend(\"tools\", { local: { containers: [here] }, environments: [environment(\"production\", { containers: [first, second] })] });\n",
    ))],
    &["refuses, written at backend.ts:4: ", "`container:web` is stated more than once, by `environment:production`"],
)]
#[case::cycle_in_an_environment_whose_daemon_local_also_holds(
    &[("backend.ts", concat!(
        "import { backend, daemon, environment } from \"zirbana\";\nconst here = daemon(\"api\", { command: [\"a\"] });\n",
        "const there = { id: \"daemon:api\", command: [\"b\"], after: [\"daemon:api\"] };\n",
        "export default backend(\"tools\", { local: { daemons: [here] }, environments: [environment(\"production\", { daemons: [there] })] });\n",
    ))],
    &["refuses, written at backend.ts:4: ", "`daemon:api` starts after itself, through `after`"],
)]
#[case::python_field_of_a_record_a_builder_returned(
    &[("backend.py", concat!(
        "from zirbana import backend, daemon\nfirst = daemon(\"first\", command=[\"first\"])\nsecond = daemon(\"Second\", command=[\"second\"])\n",
        "tools = backend(\"tools\", local={\"daemons\": [first, second]})\n",
    ))],
    &["refuses, written at backend.py:3: local.daemons[1].id: "],
)]
fn refused_document_names_the_line_its_refused_record_was_written_at(#[case] files: &[(&str, &str)], #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    assert_failed(&engine(root.path(), &["emit"])?.output()?, ExitCode::DataErr, named);
    Ok(())
}

#[rstest]
#[case::missing(|_: &Path| Ok(()), ExitCode::NoInput, &["`backend.ts`", "`backend.py`"])]
#[case::unreadable(
    |root: &Path| fs_err::write(root.join("backend.ts"), DOCUMENT).and_then(|()| fs_err::set_permissions(root.join("backend.ts"), Permissions::from_mode(0o000))),
    ExitCode::NoPerm,
    &["could not read the definition: ", "`backend.ts`"],
)]
#[case::directory(|root: &Path| fs_err::create_dir(root.join("backend.py")), ExitCode::IoErr, &["could not read the definition: ", "`backend.py`"])]
fn definition_the_engine_cannot_read_exits_by_its_io_error(#[case] made: fn(&Path) -> io::Result<()>, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(&[])?;
    made(root.path())?;
    assert_failed(&engine(root.path(), &["emit"])?.output()?, status, named);
    Ok(())
}

#[rstest]
#[case::node_absent("backend.ts", None, ExitCode::Unavailable, &["could not start node: "])]
#[case::python_absent("backend.py", None, ExitCode::Unavailable, &["could not start python3: "])]
#[case::runtime_writing_a_map_with_text_after_it(
    "backend.ts",
    Some(concat!(
        "#!/bin/sh\nprintf '%s' '{\"schema\":\"<version>\",\"backend\":\"Tools\"}' > \"$ZIRBANA_OUTDIR/document.json\"\n",
        "printf '%s' '[[[], \"backend.ts\", 3]] []' > \"$ZIRBANA_OUTDIR/written.json\"\n",
    )),
    ExitCode::Config,
    &["definition `backend.ts`", "map of its records' sites"],
)]
fn runtime_on_path_exits_its_status_and_names_the_fault(#[case] file: &str, #[case] node: Option<&str>, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(&[(file, DOCUMENT)])?;
    node.into_iter().try_for_each(|script| {
        let path = root.path().join("node");
        fs_err::write(&path, script.replace("<version>", VERSION))?;
        fs_err::set_permissions(path, Permissions::from_mode(0o755))
    })?;
    assert_failed(&engine(root.path(), &["emit"])?.env("PATH", ".").output()?, status, named);
    Ok(())
}

#[test]
fn failed_run_under_quiet_still_reports_its_error() -> io::Result<()> {
    let root = folder(&[])?;
    assert_failed(&engine(root.path(), &["-q", "emit"])?.output()?, ExitCode::NoInput, &["error: ", "`backend.ts`", "`backend.py`"]);
    Ok(())
}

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

// --- [RUN_FOLDER]

#[rstest]
#[case::document(&[("backend.ts", DOCUMENT)], ExitCode::Ok)]
#[case::killed_after_writing_into_its_folder(
    &[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync(`${process.env.ZIRBANA_OUTDIR}/kept`, ""); process.kill(process.pid, "SIGKILL");"#)],
    ExitCode::Config,
)]
#[case::python_killed_after_writing_into_its_folder(
    &[("backend.py", "import os, signal\n\nopen(os.path.join(os.environ[\"ZIRBANA_OUTDIR\"], \"kept\"), \"x\").close()\nos.kill(os.getpid(), signal.SIGKILL)\n")],
    ExitCode::Config,
)]
fn run_leaves_no_file_behind(#[case] files: &[(&str, &str)], #[case] status: ExitCode) -> io::Result<()> {
    let (root, temporary) = (folder(files)?, TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?);
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"])?.env("TMPDIR", temporary.path()).output()?;
    assert_eq!(
        (ExitCode::try_from(output.status), listed(temporary.path())?, listed(root.path())?),
        (Ok(status), BTreeSet::new(), before),
        "status, an empty temporary folder, and the definition's folder as it was: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn run_folder_of_an_engine_that_ended_mid_run_is_removed_by_the_next_run() -> io::Result<()> {
    let hanging = r#"process.stdout.write("started\n"); setInterval(() => process.stdout.write("."), 100); await new Promise(() => {});"#;
    let (root, temporary) = (folder(&[("backend.ts", hanging)])?, TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?);
    let kept = [format!("zirbana-{}-running", std::process::id()), "zirbana-unnumbered".to_owned()].map(|name| temporary.path().join(name));
    kept.iter().try_for_each(fs_err::create_dir)?;
    let mut interrupted = engine(root.path(), &["emit"])?.env("TMPDIR", temporary.path()).stderr(Stdio::piped()).spawn()?;
    let mut lines = interrupted.stderr.take().map(|stderr| BufReader::new(stderr).lines());
    let started = lines.as_mut().and_then(Iterator::next).transpose()?;
    interrupted.kill()?;
    let killed = interrupted.wait()?;
    drop(lines);
    let left = listed(temporary.path())?;
    let next = folder(&[("backend.ts", DOCUMENT)])?;
    let output = engine(next.path(), &["emit"])?.env("TMPDIR", temporary.path()).output()?;
    let engine_of = |name: &str| Some(name.strip_prefix("zirbana-")?.split_once('-')?.0.parse::<u32>());
    let orphaned = left.iter().filter(|held| held.file_name().and_then(|name| name.to_str()).and_then(engine_of) == Some(Ok(interrupted.id()))).count();
    assert_eq!(
        (started.as_deref(), killed.success(), orphaned, ExitCode::try_from(output.status), listed(temporary.path())?),
        (Some("started"), false, 1, Ok(ExitCode::Ok), BTreeSet::from(kept)),
        "the definition started, its engine ended by a kill leaving its folder, and the next run removing that folder alone: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

// --- [OUTPUT]

#[test]
fn reader_that_closed_stdout_ends_a_document_past_the_pipe_buffer_as_success() -> io::Result<()> {
    let long = r#"export default { schema: "<version>", backend: "tools", local: { daemons: [{ id: "daemon:exporter", command: ["exporter", "a".repeat(200000)] }] } };"#;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let root = folder(&[("backend.ts", long)])?;
    let output = engine(root.path(), &["emit"])?.stdout(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr)), (Ok(ExitCode::Ok), "".into()), "status, and an empty stderr");
    Ok(())
}

#[test]
fn stdout_the_engine_cannot_write_exits_io_err() -> io::Result<()> {
    let root = folder(&[("backend.ts", DOCUMENT)])?;
    let mut command = Command::new("sh");
    command.args(["-c", r#"exec "$0" emit 1< backend.ts"#, env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana")]).current_dir(&root).env("PATH", path()?).env("HOME", root.path()).env_remove("ZIRBANA_LOG");
    let output = command.output()?;
    assert_failed(&output, ExitCode::IoErr, &["could not print the document: "]);
    Ok(())
}

#[test]
fn report_on_a_closed_stderr_exits_by_its_io_error() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let root = folder(&[])?;
    let output = engine(root.path(), &["emit"])?.stderr(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::TempFail), b"".as_slice()), "status of a broken pipe, and an empty stdout");
    Ok(())
}

#[test]
fn report_into_a_file_past_its_size_limit_exits_io_err() -> io::Result<()> {
    let root = folder(&[])?;
    let mut command = Command::new("sh");
    command.args(["-c", r#"trap "" XFSZ; ulimit -f 0; exec "$0" emit 2> out"#, env!("CARGO_BIN_FILE_ZIRBANA_CLI_zirbana")]).current_dir(&root).env("HOME", root.path()).env_remove("ZIRBANA_LOG");
    let output = command.output()?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice()),
        (Ok(ExitCode::IoErr), b"".as_slice(), b"".as_slice()),
        "status, and no output on the streams left to the engine"
    );
    Ok(())
}

// --- [RESOURCES]

#[rstest]
#[case::typescript_in_the_root_its_config_states(NODE, &[("apps/shop/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src" } } // the app's own"#)], "apps/shop/src/zirbana/resources.ts")]
#[case::typescript_in_the_root_a_package_in_node_modules_states(
    NODE,
    &[("node_modules/@shop/base/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/lib" } }"#), ("apps/shop/tsconfig.json", r#"{ "extends": "@shop/base" }"#)],
    "apps/shop/lib/zirbana/resources.ts",
)]
#[case::dotnet_beside_its_project_file(DOTNET, &[("apps/api/Api.csproj", r#"<Project Sdk="Microsoft.NET.Sdk.Web" />"#)], "apps/api/zirbana/Zirbana.g.cs")]
#[case::python_inside_its_package_under_src(PYTHON_APP, &[PYPROJECT, ("apps/ingest/src/ingest/__init__.py", "")], "apps/ingest/src/ingest/zirbana/__init__.py")]
#[case::python_inside_the_package_it_has_yet_to_hold(PYTHON_APP, &[PYPROJECT], "apps/ingest/ingest/zirbana/__init__.py")]
#[case::rust_beside_its_binary_root(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN], "apps/tiler/src/backend/mod.rs")]
#[case::rust_beside_the_binary_bin_names(RUST_IMPORT, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, IMPORT], "apps/tiler/src/bin/backend/mod.rs")]
#[case::rust_beside_the_binary_default_run_names(RUST, &[("apps/tiler/Cargo.toml", cargo!("default-run = \"import\"\n")), MAIN, IMPORT], "apps/tiler/src/bin/backend/mod.rs")]
#[case::rust_beside_its_library_over_the_binary_bin_names(
    RUST_IMPORT,
    &[("apps/tiler/Cargo.toml", cargo!("\n[lib]\npath = \"src/core/lib.rs\"\n")), ("apps/tiler/src/core/lib.rs", ""), IMPORT],
    "apps/tiler/src/core/backend/mod.rs",
)]
#[case::rust_over_a_folder_the_engine_wrote(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, ("apps/tiler/src/backend/.gitignore", "*\n"), ("apps/tiler/src/backend/mod.rs", "// stale\n")],
    "apps/tiler/src/backend/mod.rs",
)]
fn app_file_sits_where_its_project_reads_it_in_a_folder_ignoring_itself(#[case] source: &str, #[case] files: &[(&str, &str)], #[case] file: &str) -> io::Result<()> {
    let definition = app(source);
    let root = folder(&[files, &[("backend.ts", definition.as_str())]].concat())?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let within = root.path().join(file);
    let ignored = within.parent().map(|parent| fs_err::read_to_string(parent.join(".gitignore"))).transpose()?;
    let written = fs_err::read_to_string(&within)?;
    assert_eq!(
        (ExitCode::try_from(output.status), ignored.as_deref(), written.contains("Generated by zirbana from the declaration of app `shop`")),
        (Ok(ExitCode::Ok), Some("*\n"), true),
        "status, a `.gitignore` of `*` beside the file, and the file the engine wrote at `{file}`: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

#[test]
fn app_file_takes_a_new_files_mode_and_is_written_again_only_when_its_bytes_differ() -> io::Result<()> {
    let root = folder(&[("backend.ts", &app(NODE)), ("apps/shop/package.json", "{}"), ("probe", "")])?;
    let within = root.path().join("apps/shop/zirbana/resources.ts");
    let ran = |at: &Path| engine(at, &["emit"]).and_then(|mut command| command.output()).map(|output| ExitCode::try_from(output.status));
    let first = ran(root.path())?;
    let (mode, stamped) = (fs_err::metadata(&within)?.permissions().mode(), fs_err::metadata(&within)?.modified()?);
    let wanted = fs_err::read(&within)?;
    let again = ran(root.path())?;
    let held = fs_err::metadata(&within)?.modified()?;
    fs_err::write(&within, "// edited\n")?;
    let edited = ran(root.path())?;
    assert_eq!(
        ([first, again, edited], mode & 0o777, held, fs_err::read(&within)?),
        ([Ok(ExitCode::Ok), Ok(ExitCode::Ok), Ok(ExitCode::Ok)], fs_err::metadata(root.path().join("probe"))?.permissions().mode() & 0o777, stamped, wanted),
        "three runs, the mode a file `fs::write` makes, no write over bytes that hold, and a write over an edit"
    );
    Ok(())
}

#[test]
fn run_writing_app_files_records_its_root_and_gives_each_fixture_its_structure_from_it() -> io::Result<()> {
    let definition = app(NODE).replace(r#"extensions: ["vector"]"#, r#"extensions: ["vector"], structure: "./sql""#);
    let root = folder(&[("backend.ts", &definition), ("apps/shop/package.json", "{}")])?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let file = fs_err::read_to_string(root.path().join("apps/shop/zirbana/resources.ts"))?;
    let roots = fs_err::read_dir(root.path().join(".zirbana/roots"))?.map(|entry| entry.and_then(|held| fs_err::read(held.path()).map(|bytes| (held.file_name(), bytes))));
    let roots = roots.collect::<io::Result<Vec<_>>>()?;
    let named = roots.iter().map(|(name, bytes)| (name.len(), name.to_str().is_some_and(|text| text.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())), bytes.clone()));
    let canonical = fs_err::canonicalize(&root)?.into_os_string().into_encoded_bytes();
    assert_eq!(
        (ExitCode::try_from(output.status), file.contains(r#"{"postgres":{"extensions":["vector"],"structure":{"folder":"apps/shop/sql","allow":[]}}}"#), named.collect::<Vec<_>>()),
        (Ok(ExitCode::Ok), true, vec![(12, true, canonical)]),
        "status, the request of `db` holding its `structure` as a path from the root, and one entry of 12 lowercase hex digits holding the root's canonical path: {file}"
    );
    Ok(())
}

#[rstest]
#[case::typescript_config_extending_a_package_no_folder_holds(
    NODE,
    &[("apps/shop/tsconfig.json", r#"{ "extends": "@tsconfig/node26/tsconfig.json" }"#)],
    ExitCode::DataErr,
    &["app `shop`", "@tsconfig/node26/tsconfig.json"],
)]
#[case::typescript_app_with_no_folder(NODE, &[], ExitCode::Ok, &[])]
#[case::dotnet_app_with_no_project_file(DOTNET, &[("apps/api/.keep", "")], ExitCode::Ok, &[])]
#[case::dotnet_app_of_an_fsharp_project(r#"{ dotnet: { project: "./apps/api/Api.fsproj" } }"#, &[("apps/api/Api.fsproj", r#"<Project Sdk="Microsoft.NET.Sdk" />"#)], ExitCode::Ok, &[])]
#[case::python_app_with_no_project_file(PYTHON_APP, &[("apps/ingest/.keep", "")], ExitCode::Ok, &[])]
#[case::rust_library_named_backend(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[lib]\nname = \"backend\"\n")), ("apps/tiler/src/lib.rs", ""), MAIN],
    ExitCode::DataErr,
    &["app `shop`", "its library takes the name `backend`"],
)]
#[case::rust_dependency_renamed_backend(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[dependencies]\nbackend = { package = \"tiles\", version = \"1\" }\n")), MAIN],
    ExitCode::DataErr,
    &["app `shop`", "its dependency `tiles`"],
)]
#[case::rust_module_file_of_its_own(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), OWN_MODULE, ("apps/tiler/src/backend.rs", "")], ExitCode::DataErr, &["app `shop`", "src/backend.rs`"])]
#[case::rust_module_folder_of_its_own(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), OWN_MODULE, ("apps/tiler/src/backend/mod.rs", "")], ExitCode::DataErr, &["app `shop`", "src/backend`"])]
#[case::rust_module_name_held_by_a_file(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, ("apps/tiler/src/backend", "")], ExitCode::DataErr, &["app `shop`", "its own module", "src/backend`"])]
#[case::rust_binaries_and_none_named(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, IMPORT], ExitCode::DataErr, &["app `shop`", "no one binary, which `bin` must name"])]
#[case::rust_bin_naming_no_binary(r#"{ rust: { folder: "./apps/tiler", bin: "tiles" } }"#, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN], ExitCode::DataErr, &["app `shop`", "no binary `tiles`"])]
#[case::rust_folder_with_no_manifest(RUST, &[MAIN], ExitCode::Ok, &[])]
fn app_file_refused_or_left_out_writes_nothing(#[case] source: &str, #[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] parts: &[&str]) -> io::Result<()> {
    let definition = app(source);
    let root = folder(&[files, &[("backend.ts", definition.as_str())]].concat())?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"])?.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), ordered(&stderr, parts), listed(root.path())?),
        (Ok(status), parts, before),
        "status, the parts stderr names in order, and the definition's folder as it was: {stderr}"
    );
    Ok(())
}

#[test]
fn python_app_imports_its_resources_and_fixtures_from_inside_its_package() -> io::Result<()> {
    let definition = concat!(
        r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:ingest", source: { python: { folder: "./apps/ingest" } }, "#,
        r#"needs: { db: { postgres: { extensions: ["vector"] } }, jobs: "queue" }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#,
    );
    let root = folder(&[("backend.ts", definition), ("apps/ingest/pyproject.toml", "[project]\nname = \"ingest\"\nversion = \"0.1.0\"\n"), ("apps/ingest/src/ingest/__init__.py", "")])?;
    let emitted = engine(root.path(), &["emit"])?.output()?;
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
        ("ZIRBANA_JOBS_URL", "postgresql://ingest_jobs:hush-jobs@127.0.0.1:5432/ingest_db"),
        ("ZIRBANA_JOBS_NAME", "ingest_jobs"),
        ("ZIRBANA_JOBS_TLS", "true"),
        ("ZIRBANA_LOG_LEVEL", "info"),
        ("ZIRBANA_STRIPE_KEY", "sk_test_hush"),
    ];
    let read = "from ingest.zirbana import fixtures, resources\nr = resources()\nprint(r, r.db.pool_url, r.stripe_key, fixtures.db.request)";
    let ran = Command::new("python3").args(["-c", read]).current_dir(root.path().join("apps/ingest/src")).env("PATH", path()?).envs(variables).output()?;
    let want = concat!(
        "Resources(db=RelationalDatabase(host='127.0.0.1', port=5432, user='ingest_db', database='ingest_db', tls=False), ",
        "jobs=Queue(store='postgres', name='ingest_jobs', tls=True), log_level='info') ",
        "postgresql://ingest_db:hush-db@127.0.0.1:6432/ingest_db sk_test_hush {\"postgres\":{\"extensions\":[\"vector\"]}}\n",
    );
    assert_eq!(
        (ExitCode::try_from(emitted.status), ran.status.code(), String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr)),
        (Ok(ExitCode::Ok), Some(0), want.into(), "".into()),
        "emit's status, then `from ingest.zirbana import resources` with its queue homed in the database of the app receiving it: {}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    Ok(())
}

// --- [ENDS]

#[rstest]
#[case::at_an_interrupt(Signal::INT, "error: `emit` took `INT`, so it stopped waiting on each call it held and started no other\n")]
#[case::at_a_termination(Signal::TERM, "error: `emit` took `TERM`, so it stopped waiting on each call it held and started no other\n")]
fn a_definition_that_never_prints_ends_as_a_temporary_failure_at_a_signal_and_ends_with_it(#[case] sent: Signal, #[case] stderr: &str) -> io::Result<()> {
    const HANGING: &str = concat!(
        "import { openSync, readFileSync, writeSync } from 'node:fs';\n",
        "writeSync(openSync(process.env.ZIRBANA_TRIAL_HELD, 'w'), `${process.pid}\\n`);\n",
        "readFileSync(process.env.ZIRBANA_TRIAL_NEVER);\n",
    );
    let root = folder(&[("backend.ts", HANGING)])?;
    let (held, never) = (root.path().join("held"), root.path().join("never"));
    let made = Command::new("mkfifo").arg(&held).arg(&never).status()?;
    let engine = engine(root.path(), &["emit"])?.env("ZIRBANA_TRIAL_HELD", &held).env("ZIRBANA_TRIAL_NEVER", &never).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let pid = Pid::from_child(&engine);
    let (output, definition, rest) = thread::scope(|scope| -> io::Result<_> {
        let waited = scope.spawn(|| {
            let output = engine.wait_with_output();
            fs_err::OpenOptions::new().write(true).open(&held).map(drop).and(output)
        });
        let mut reader = BufReader::new(fs_err::File::open(&held)?);
        let mut definition = String::new();
        reader.read_line(&mut definition)?;
        (!definition.is_empty()).then(|| kill_process(pid, sent)).transpose()?;
        let mut rest = Vec::new();
        reader.read_to_end(&mut rest)?;
        Ok((waited.join().map_err(|_| io::Error::other("the engine's waiter panicked"))??, definition, rest))
    })?;
    assert_eq!(
        (made.success(), definition.ends_with('\n'), ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).into_owned(), output.stdout, rest),
        (true, true, Ok(ExitCode::TempFail), stderr.to_owned(), Vec::new(), Vec::new()),
        "the definition's program started, held its end of `held` open, and never printed, so the signal ended the run, and the program's end of `held` closed with it"
    );
    Ok(())
}
