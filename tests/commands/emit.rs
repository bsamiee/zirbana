mod app_file;

use std::collections::BTreeSet;
use std::fs::Permissions;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rstest::rstest;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;

use super::{Process, accepted};

// --- [CONSTANTS] -----------------------------------------------------------------------

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DOCUMENT: &str = r#"export default { schema: "<version>", backend: "tools" };"#;
const SDK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/packages/python/zirbana/python");
const PYTHON: &str = "from zirbana import backend\n\ntools = backend(\"tools\")\n";
const FAILED: &str = "definition `backend.ts` failed: ";
const FAILED_PYTHON: &str = "definition `backend.py` failed: ";
const UNDECLARED: &str = "`backend.ts` declares no backend: it has no default export, or one JSON cannot hold";
// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("a document reads as no JSON")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn folder(files: &[(&str, &str)]) -> io::Result<TempDir> {
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    files.iter().try_for_each(|(file, text)| {
        let path = root.path().join(file);
        fs_err::create_dir_all(path.parent().unwrap_or_else(|| root.path()))?;
        fs_err::write(path, text.replace("<version>", VERSION))
    })?;
    Ok(root)
}

fn engine(root: &Path, arguments: &[&str]) -> Command {
    let mut command = super::engine(root);
    command.args(arguments).env("PYTHONPATH", SDK).env("PYTHONDONTWRITEBYTECODE", "1").env_remove("PYTHONHOME").env_remove("ZIRBANA_RUNNER");
    command
}

fn listed(folder: &Path) -> io::Result<BTreeSet<PathBuf>> {
    let entries = fs_err::read_dir(folder)?
        .map(|entry| {
            let entry = entry?;
            let path = entry.path();
            let children = entry.file_type()?.is_dir().then(|| listed(&path)).transpose()?;
            Ok(core::iter::once(path).chain(children.into_iter().flatten()))
        })
        .collect::<io::Result<Vec<_>>>()?;
    Ok(entries.into_iter().flatten().collect())
}

#[track_caller]
fn document(output: &Output) -> Result<Value, Failure> {
    assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::Ok), "status: {}", String::from_utf8_lossy(&output.stderr));
    Ok(zirbana_document::wire::read(&output.stdout)?)
}

#[track_caller]
fn assert_failed(output: &Output, status: ExitCode, parts: &[&str]) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(status), b"".as_slice()), "{stderr}");
    assert_eq!(parts.iter().copied().try_fold(stderr.as_ref(), |rest, part| rest.split_once(part).map(|(_, after)| after).ok_or(part)).err(), None, "{stderr}");
}

// --- [DOCUMENT]

#[rstest]
#[case::typescript("backend.ts", include_str!("../fixtures/definitions/queue-homes/backend.ts"))]
#[case::python("backend.py", include_str!("../fixtures/definitions/queue-homes/backend.py"))]
fn each_declaration_host_preserves_the_owners_and_targets_on_the_wire(#[case] file: &str, #[case] source: &str) -> Result<(), Failure> {
    let wanted = include_str!("../fixtures/definitions/queue-homes/document.json").replace("<version>", VERSION);
    let root = folder(&[(file, source)])?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_eq!((document(&output)?, listed(root.path())?), (zirbana_document::wire::read::<Value>(wanted.as_bytes())?, before), "{file}");
    Ok(())
}

#[rstest]
#[case::typescript(
    "backend.ts",
    r#"
    import { backend, container } from "zirbana";
    export default backend("studio", { local: { containers: [
        container("api", { image: "busybox:1.37.0", keep: { restart: null } }),
        container("jobs", { image: "busybox:1.37.0", keep: {} }),
        container("worker", { image: "busybox:1.37.0" }),
    ] } });
"#
)]
#[case::python(
    "backend.py",
    r#"
from zirbana import backend, container
studio = backend("studio", local={"containers": [
    container("api", image="busybox:1.37.0", keep={"restart": None}),
    container("jobs", image="busybox:1.37.0", keep={}),
    container("worker", image="busybox:1.37.0"),
]})
"#
)]
fn hosts_preserve_explicit_nested_null_and_omit_unsupplied_builder_fields(#[case] file: &str, #[case] source: &str) -> Result<(), Failure> {
    let root = folder(&[(file, source)])?;
    let found = document(&engine(root.path(), &["emit"]).output()?)?;
    assert_eq!(
        found,
        json!({"schema": VERSION, "backend": "studio", "local": {"containers": [
            {"id": "container:api", "image": "busybox:1.37.0", "keep": {"restart": null}},
            {"id": "container:jobs", "image": "busybox:1.37.0", "keep": {}},
            {"id": "container:worker", "image": "busybox:1.37.0"},
        ]}}),
        "{file}"
    );
    Ok(())
}

#[rstest]
#[case::typescript(
    3,
    4,
    "backend.ts",
    r#"
import { app, backend, node } from "zirbana";
const shop = app("shop", node("./shop", { env: { MODE: "missingShop" } }));
const worker = app("worker", node("./worker", { env: { INBOX: "missingWorker" } }));
export default backend("studio", { apps: [shop, worker] });
"#
)]
#[case::python(
    4,
    5,
    "backend.py",
    r#"
from zirbana import app, backend, node

shop = app("shop", node("./shop", env={"MODE": "missingShop"}))
worker = app("worker", node("./worker", env={"INBOX": "missingWorker"}))
studio = backend("studio", apps=[shop, worker])
"#
)]
fn hosts_report_both_independently_unresolved_build_settings(#[case] shop: u32, #[case] worker: u32, #[case] file: &str, #[case] source: &str) -> io::Result<()> {
    let root = folder(&[(file, source)])?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, ExitCode::DataErr, &[]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut reports = stderr.lines().filter_map(|line| line.split_once("written at ").map(|(_, diagnostic)| diagnostic)).collect::<Vec<_>>();
    reports.sort_unstable();
    let mut wanted = [
        format!("{file}:{shop}: `MODE` of `app:shop` names `shop.missingShop`, which `app:shop` does not hold"),
        format!("{file}:{worker}: `INBOX` of `app:worker` names `worker.missingWorker`, which `app:worker` does not hold"),
    ];
    wanted.sort_unstable();
    assert_eq!(reports, wanted.each_ref().map(String::as_str), "each missing setting is reported at its app's writer: {stderr}");
    Ok(())
}

#[rstest]
#[case::typescript(
    &[
        ("package.json", "{}"),
        ("backend.ts", concat!(
            r#"import { writeSync } from "node:fs"; console.log("logging parts"); process.stdout.write("streaming parts\n"); writeSync(1, "writing parts\n"); "#,
            r#"process.emitWarning("unpinned parts"); export default { schema: "<version>", "#,
            r#"local: { daemons: [{ command: ["exporter", "å".repeat(1 << 20)], id: "daemon:exporter" }] }, backend: "tools" };"#,
        )),
    ],
    r#"{"schema":"<version>","local":{"daemons":[{"command":["exporter","<large argument>"],"id":"daemon:exporter"}]},"backend":"tools"}"#,
    &["logging parts", "streaming parts", "writing parts", "Warning: unpinned parts"],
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
    let output = engine(root.path(), &["emit"]).env_remove("NODE_NO_WARNINGS").env_remove("NODE_REDIRECT_WARNINGS").env_remove("PYTHONWARNINGS").output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let wanted = document.replace("<version>", VERSION).replace("<large argument>", &"å".repeat(1 << 20));
    let differs = output.stdout.iter().zip(wanted.bytes()).position(|(&found, wanted)| found != wanted);
    assert_eq!((ExitCode::try_from(output.status), output.stdout.len(), differs), (Ok(ExitCode::Ok), wanted.len(), None), "the original document bytes on stdout: {stderr}");
    assert_eq!(named.iter().copied().map(|part| stderr.matches(part).count()).collect::<Vec<_>>(), vec![1; named.len()], "one copy of each definition message: {stderr}");
    Ok(())
}

#[rstest]
#[case::typescript("backend.ts", DOCUMENT)]
#[case::python("backend.py", PYTHON)]
fn definition_changed_between_two_runs_prints_its_new_document(#[case] file: &str, #[case] definition: &str) -> Result<(), Failure> {
    let root = folder(&[(file, definition)])?;
    let first = document(&engine(root.path(), &["emit"]).output()?)?;
    fs_err::write(root.path().join(file), definition.replace("<version>", VERSION).replace("tools", "shops"))?;
    let second = document(&engine(root.path(), &["emit"]).output()?)?;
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
    let printed = document(&engine(root.path(), &["emit"]).env(setting.0, setting.1).output()?)?;
    assert_eq!(printed, json!({ "schema": VERSION, "backend": "tools" }), "the document of a definition importing a file beside it, under {setting:?}");
    Ok(())
}

#[rstest]
#[case::typescript_as_no_main_module(("backend.ts", r#"export default { schema: "<version>", backend: import.meta.main ? "main" : "tools" };"#), "tools")]
#[case::python_aliases_one_backend_in_the_module_of_its_stem(("backend.py", "from zirbana import backend\n\ntools = backend(__name__)\nalias = tools\n"), "backend")]
#[case::reading_stdin(("backend.ts", r#"import { readFileSync } from "node:fs"; export default { schema: "<version>", backend: readFileSync(0, "utf8") || "tools" };"#), "tools")]
#[case::throwing_from_a_timer_after_its_module_evaluated(
    ("backend.ts", r#"setTimeout(() => { throw new Error("broke after its module evaluated"); }, 60_000); export default { schema: "<version>", backend: "tools" };"#),
    "tools",
)]
fn definition_prints_the_backend_its_module_evaluates_to(#[case] definition: (&str, &str), #[case] backend: &str) -> Result<(), Failure> {
    let root = folder(&[definition, ("input", "shops")])?;
    let input = fs_err::File::open(root.path().join("input"))?.into_file();
    let output = Process::start(engine(root.path(), &["emit"]).stdin(input), Some(tempfile::tempfile()?))?.output()?;
    assert_eq!(document(&output)?, json!({ "schema": VERSION, "backend": backend }), "the backend as the module evaluated it, with the engine's stdin held from it");
    Ok(())
}

#[test]
fn runner_the_launcher_names_runs_a_definition_with_no_package_above_it() -> Result<(), Failure> {
    let runner = fs_err::canonicalize(concat!(env!("CARGO_MANIFEST_DIR"), "/packages/javascript/zirbana/dist/definition.js"))?;
    let root = TempDir::new()?;
    fs_err::write(root.path().join("backend.ts"), DOCUMENT.replace("<version>", VERSION))?;
    let runner = url::Url::from_file_path(runner).map_err(|()| io::Error::other("the launcher runner needs an absolute file URL"))?;
    let output = engine(root.path(), &["emit"]).env("ZIRBANA_RUNNER", runner.as_str()).output()?;
    assert_eq!(document(&output)?, json!({ "schema": VERSION, "backend": "tools" }), "the document, from a folder no `node_modules` sits above");
    Ok(())
}

// --- [FAULTS]

#[rstest]
#[case::throwing_after_logs_past_the_pipe_buffer(
    r#"console.log(`${"a".repeat(1 << 20)} logs end`); throw new Error("definition broke after its logs");"#,
    " logs end",
    "definition broke after its logs"
)]
#[case::throwing_after_writes_through_its_own_handle_on_stderr(
    r#"import { Socket } from "node:net"; new Socket({ fd: 2, readable: false }).write(`${"a".repeat(1 << 20)} writes end\n`); throw new Error("broke after its own writes");"#,
    " writes end",
    "broke after its own writes"
)]
fn a_failing_definition_drains_its_full_diagnostic_stream(#[case] source: &str, #[case] marker: &str, #[case] cause: &str) -> io::Result<()> {
    let root = folder(&[("backend.ts", source)])?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, ExitCode::Config, &[marker, cause, FAILED]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let written = stderr.lines().find_map(|line| line.strip_suffix(marker)).ok_or_else(|| io::Error::other("the definition's stderr line"))?;
    assert_eq!((written.len(), written.bytes().position(|byte| byte != b'a')), (1 << 20, None), "every byte of the definition's write reaches stderr before its error");
    Ok(())
}

#[rstest]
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
    &["`backend.py` declares a backend JSON cannot hold: ", "Out of range float values", FAILED_PYTHON],
)]
#[case::document_already_in_its_folder(
    &[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync(`${process.env.ZIRBANA_OUTDIR}/document.json`, "{}"); export default { schema: "<version>", backend: "tools" };"#)],
    ExitCode::Config,
    &["EEXIST", "document.json", FAILED],
)]
#[case::document_the_engine_cannot_read(
    &[("backend.ts", r#"import { mkdirSync, writeFileSync } from "node:fs";
mkdirSync(`${process.env.ZIRBANA_OUTDIR}/document.json`);
writeFileSync(`${process.env.ZIRBANA_OUTDIR}/written.json`, "[]");
process.exit(0);"#)],
    ExitCode::IoErr,
    &["document.json", "Is a directory"],
)]
#[case::python_backends_of_the_same_name_are_distinct(
    &[("backend.py", "from zirbana import backend\nfirst = backend('tools')\nsecond = backend('tools')\n")],
    ExitCode::Config,
    &["`backend.py` declares 2 backends, `first`, `second`", "a definition declares one", FAILED_PYTHON],
)]
fn definition_at_fault_exits_its_status_and_names_the_fault(#[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, status, named);
    Ok(())
}

#[test]
fn two_definitions_are_refused_before_either_is_evaluated() -> io::Result<()> {
    let root = folder(&[("backend.ts", "import { writeFileSync } from 'node:fs'; writeFileSync('reached-ts', '');"), ("backend.py", "from pathlib import Path\nPath('reached-py').touch()\n")])?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, ExitCode::Config, &["holds both `backend.ts` and `backend.py`", "a definition is one file"]);
    assert_eq!(listed(root.path())?, before, "neither entry point may run before definition selection succeeds");
    Ok(())
}

#[rstest]
#[case::field_of_a_record_a_builder_returned(
    &[
        ("backend.ts", concat!(
            "import { backend, daemon } from 'zirbana';\nimport { second } from './jobs.ts';\n",
            "const first = daemon('first', { command: ['first'] });\nexport default backend('tools', { local: { daemons: [first, second] } });\n",
        )),
        ("jobs.ts", "import { daemon } from 'zirbana';\n\nexport const second = daemon('Second', { command: ['second'] });\n"),
    ],
    &["refuses, written at jobs.ts:3: local.daemons[1].id:", "`Second`"],
)]
#[case::field_the_writer_passed_beside_records_of_builders(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"first\", { command: [\"first\"] });\n",
        "export default backend(\"tools\", { local: { daemons: [first, { id: \"daemon:Second\", command: [\"second\"] }] } });\n",
    ))],
    &["refuses, written at backend.ts:3: local.daemons[1].id:", "`Second`"],
)]
#[case::rule_across_records_of_builders(
    &[("backend.ts", concat!(
        "import { backend, daemon } from \"zirbana\";\nconst first = daemon(\"api\", { command: [\"a\"] });\n",
        "const second = daemon(\"api\", { command: [\"b\"] });\nexport default backend(\"tools\", { local: { daemons: [first, second] } });\n",
    ))],
    &["refuses, written at backend.ts:3: `daemon:api` is stated more than once"],
    &["backend.ts:2"],
)]
#[case::rule_across_records_of_an_environment_whose_identity_local_also_holds(
    &[
        ("backend.ts", concat!(
            "import { backend, container, environment } from 'zirbana';\nimport { first, second } from './production.ts';\n",
            "const here = container('web', { image: 'busybox:1.37.0' });\n",
            "export default backend('tools', { local: { containers: [here] }, environments: [environment('production', { containers: [first, second] })] });\n",
        )),
        ("production.ts", concat!(
            "import { container } from 'zirbana';\nexport const first = container('web', { image: 'busybox:1.37.0' });\n",
            "\nexport const second = container('web', { image: 'busybox:1.37.0' });\n",
        )),
    ],
    &["refuses, written at production.ts:4: `container:web` is stated more than once, by `environment:production`"],
    &["production.ts:2"],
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
    &["refuses, written at backend.py:3: local.daemons[1].id:", "`Second`"],
)]
fn refused_document_names_its_primary_writer_and_only_related_writers(#[case] files: &[(&str, &str)], #[case] named: &[&str], #[case(default(&[]))] related: &[&str]) -> io::Result<()> {
    let root = folder(files)?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, ExitCode::DataErr, named);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let writers = stderr.lines().filter_map(|line| line.trim_start().strip_prefix("related: ")).collect::<Vec<_>>();
    assert_eq!(writers, related, "each related site belongs to the refused declaration: {stderr}");
    Ok(())
}

#[rstest]
#[case::missing(|_: &Path| Ok(()), ExitCode::NoInput, &["`backend.ts`", "`backend.py`"])]
#[case::unreadable(
    |root: &Path| fs_err::write(root.join("backend.ts"), DOCUMENT).and_then(|()| fs_err::set_permissions(root.join("backend.ts"), Permissions::from_mode(0o000))),
    ExitCode::NoPerm,
    &["could not read the definition: ", "/backend.ts`"],
)]
#[case::directory(|root: &Path| fs_err::create_dir(root.join("backend.py")), ExitCode::IoErr, &["could not read the definition: ", "/backend.py`"])]
fn definition_the_engine_cannot_read_exits_by_its_io_error(#[case] made: fn(&Path) -> io::Result<()>, #[case] status: ExitCode, #[case] named: &[&str]) -> io::Result<()> {
    let root = folder(&[])?;
    made(root.path())?;
    assert_failed(&engine(root.path(), &["emit"]).output()?, status, named);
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
    assert_failed(&engine(root.path(), &["emit"]).env("PATH", ".").output()?, status, named);
    Ok(())
}

#[test]
fn failed_run_under_quiet_still_reports_its_error() -> io::Result<()> {
    let root = folder(&[])?;
    assert_failed(&engine(root.path(), &["-q", "emit"]).output()?, ExitCode::NoInput, &["error: ", "`backend.ts`", "`backend.py`"]);
    Ok(())
}

#[test]
fn python_definition_failing_under_inspect_reports_its_throw_alone() -> io::Result<()> {
    let root = folder(&[("backend.py", "print('work reached Python')\nraise RuntimeError('definition broke')\n")])?;
    let output = Process::start(engine(root.path(), &["emit"]).env("PYTHONINSPECT", "1"), Some(tempfile::tempfile()?))?.output()?;
    assert_failed(&output, ExitCode::Config, &["work reached Python", "Traceback (most recent call last):", "backend.py\", line 2, in <module>", "RuntimeError: definition broke", FAILED_PYTHON]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!((stderr.matches("Traceback").count(), stderr.matches("SystemExit").count()), (1, 0), "one traceback for the user definition: {stderr}");
    Ok(())
}

// --- [RUN_FOLDER]

#[rstest]
#[case::document(&[("backend.ts", DOCUMENT)], ExitCode::Ok, &[])]
#[case::killed_after_writing_into_its_folder(
    &[("backend.ts", r#"import { writeFileSync, writeSync } from "node:fs";
writeFileSync(`${process.env.ZIRBANA_OUTDIR}/kept`, "definition data");
writeSync(2, "wrote definition data\n");
process.kill(process.pid, "SIGKILL");"#)],
    ExitCode::Config,
    &["wrote definition data", FAILED, "SIGKILL"],
)]
fn run_removes_its_scratch_and_preserves_a_siblings_files(#[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] diagnostic: &[&str]) -> io::Result<()> {
    let (root, temporary) = (folder(files)?, folder(&[("zirbana-2147483647-other/held", "another run's data")])?);
    let before = listed(root.path())?;
    let held = listed(temporary.path())?;
    let output = engine(root.path(), &["emit"]).env("TMPDIR", temporary.path()).output()?;
    assert_eq!(
        (ExitCode::try_from(output.status), listed(temporary.path())?, listed(root.path())?),
        (Ok(status), held, before),
        "only this invocation's scratch is removed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs_err::read_to_string(temporary.path().join("zirbana-2147483647-other/held"))?, "another run's data");
    match status {
        ExitCode::Ok => assert_eq!(output.stdout, format!(r#"{{"schema":"{VERSION}","backend":"tools"}}"#).as_bytes()),
        status => assert_failed(&output, status, diagnostic),
    }
    Ok(())
}

// --- [OUTPUT]

#[test]
fn reader_that_closed_stdout_ends_a_document_past_the_pipe_buffer_as_success() -> io::Result<()> {
    let long = r#"export default { schema: "<version>", backend: "tools", local: { daemons: [{ id: "daemon:exporter", command: ["exporter", "a".repeat(200000)] }] } };"#;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let root = folder(&[("backend.ts", long)])?;
    let output = engine(root.path(), &["emit"]).stdout(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr)), (Ok(ExitCode::Ok), "".into()), "status, and an empty stderr");
    Ok(())
}

#[test]
fn stdout_the_engine_cannot_write_exits_io_err() -> io::Result<()> {
    let root = folder(&[("backend.ts", DOCUMENT)])?;
    let entry = root.path().join("backend.ts");
    let reader = fs_err::File::open(&entry)?.into_file();
    let output = engine(root.path(), &["emit"]).stdout(reader).output()?;
    assert_failed(&output, ExitCode::IoErr, &["could not print the document", &io::Error::from(rustix::io::Errno::BADF).to_string()]);
    assert_eq!(fs_err::read_to_string(entry)?, DOCUMENT.replace("<version>", VERSION));
    Ok(())
}

#[test]
fn report_on_a_closed_stderr_exits_by_its_io_error() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let root = folder(&[])?;
    let output = engine(root.path(), &["emit"]).stderr(writer).output()?;
    assert_eq!((ExitCode::try_from(output.status), output.stdout.as_slice()), (Ok(ExitCode::TempFail), b"".as_slice()), "status of a broken pipe, and an empty stdout");
    Ok(())
}

#[test]
fn report_into_a_file_past_its_size_limit_exits_io_err() -> io::Result<()> {
    let root = folder(&[])?;
    let mut command = Command::new("sh");
    command
        .args(["-c", r#"trap "" XFSZ; ulimit -f 0; exec "$0" emit 2> out"#, env!("CARGO_BIN_EXE_zirbana")])
        .current_dir(&root)
        .env("HOME", root.path())
        .env_remove("ZIRBANA_DIR")
        .env_remove("ZIRBANA_STARTED")
        .env_remove("ZIRBANA_LOG");
    let output = command.output()?;
    assert_eq!(
        (ExitCode::try_from(output.status), output.stdout.as_slice(), output.stderr.as_slice(), fs_err::read(root.path().join("out"))?),
        (Ok(ExitCode::IoErr), b"".as_slice(), b"".as_slice(), Vec::new()),
        "status, and no output on the streams left to the engine"
    );
    Ok(())
}

// --- [ENDS]

#[rstest]
#[case::at_an_interrupt(Signal::INT, "error: `emit` took `INT`, so it stopped waiting on each call it held and started no other\n")]
#[case::at_a_termination(Signal::TERM, "error: `emit` took `TERM`, so it stopped waiting on each call it held and started no other\n")]
fn a_definition_that_never_prints_ends_as_a_temporary_failure_at_a_signal_and_ends_with_it(#[case] sent: Signal, #[case] stderr: &str) -> io::Result<()> {
    const HANGING: &str = r#"
import { spawn } from "node:child_process";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
writeFileSync(join(process.env.ZIRBANA_OUTDIR, "waiting"), "held by the definition");
const child = spawn(process.execPath, ["--input-type=module", "--eval", `
import { connect } from "node:net";
const connection = connect(process.env.ZIRBANA_TRIAL_SOCKET);
connection.once("connect", () => connection.write("ready\\n"));
`], { stdio: "inherit" });
await new Promise((resolve, reject) => { child.once("exit", resolve); child.once("error", reject); });
export default { schema: "<version>", backend: "tools" };
"#;
    let (root, sockets) = (folder(&[("backend.ts", HANGING)])?, TempDir::new_in("/tmp")?);
    let temporary = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let socket = sockets.path().join("definition.sock");
    let listener = UnixListener::bind(&socket)?;
    listener.set_nonblocking(true)?;
    let mut engine = Process::start(engine(root.path(), &["emit"]).env("ZIRBANA_TRIAL_SOCKET", socket).env("TMPDIR", temporary.path()), Some(tempfile::tempfile()?))?;
    let mut definition = BufReader::new(accepted(&listener)?);
    let mut ready = String::new();
    definition.read_line(&mut ready)?;
    assert_eq!(ready, "ready\n");
    let working = listed(temporary.path())?;
    let artifacts = working.iter().filter(|path| path.file_name().is_some_and(|name| name == "waiting")).map(fs_err::read_to_string).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(artifacts, ["held by the definition"], "the descendant's readiness follows creation of the active scratch file");
    kill_process(Pid::from_child(&engine.child), sent)?;
    let output = engine.output()?;
    let mut remaining = String::new();
    definition.read_to_string(&mut remaining)?;
    assert_eq!(
        (ExitCode::try_from(output.status), String::from_utf8_lossy(&output.stderr).as_ref(), output.stdout.as_slice(), remaining.as_str(), listed(temporary.path())?),
        (Ok(ExitCode::TempFail), stderr, b"".as_slice(), "", BTreeSet::new()),
        "cancellation releases scratch and closes a socket opened by the definition's descendant"
    );
    Ok(())
}
