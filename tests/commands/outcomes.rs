use core::{assert_matches, error::Error};
#[cfg(target_os = "linux")]
use std::net::TcpListener;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Stdio;
use std::{collections::BTreeSet, io};

use axum::http::StatusCode;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sysexits::ExitCode;
use walkdir::WalkDir;
use zirbana::names::Name;
use zirbana_deployment::requests::{CapturedStream, CapturedText, Execution, Failure, OperationResult, Progress};
use zirbana_deployment::runs::{RunReport, RunState};
use zirbana_deployment::{FailureClass, drift};
use zirbana_state::{Holder, StateKey};

use super::{CommandOutput, Project, http_refusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum ApplyReport {
    PartialPlan {
        environment: Name,
        drift: drift::Report,
        #[serde(flatten)]
        details: Map<String, Value>,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct EmptyDeployment<H> {
    environment: Name,
    holders: H,
    state: (),
}

// --- [FIXTURES] ------------------------------------------------------------------------

const HOSTS: &str = r#"apps: [{ id: "app:web", source: { node: { path: "./web" } } }],
    environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }] }]"#;

const STORE: &str = r#"state: { "s3Compatible": { bucket: "studio", endpoint: "http://127.0.0.1:1", region: "here" } }"#;

// --- [TESTS] ---------------------------------------------------------------------------

// --- [FAILURES]

#[rstest]
#[case::adoption(HOSTS, &["state", "adopt", "production", "machine:web"])]
#[case::whole_environment(r#"environments: [{ id: "environment:production" }]"#, &["apply", "production"])]
fn claim_advice_preserves_the_holder_and_refuses_a_retry(#[case] definition: &str, #[case] claiming: &[&str]) -> Result<(), Box<dyn Error>> {
    let project = Project::declaring(definition)?;
    let folder = "-team's checkout";
    fs_err::os::unix::fs::symlink(project.folder.path(), project.home.path().join(folder))?;
    let directory = format!("--directory={folder}");
    let _claim = project.claim("production")?;
    let held = CommandOutput::capture(&mut project.engine(&["state", "inspect", "production", "--json"]))?.report::<EmptyDeployment<[Holder; 1]>>(ExitCode::Ok)?;
    let claim = || CommandOutput::capture(project.engine(claiming).current_dir(&project.home).arg(&directory).env("ZIRBANA_MACHINE_WEB_KEY", "trial"));
    let refused = claim()?;
    let next = refused.stderr.lines().find_map(|line| line.strip_prefix("next: zirbana ")).and_then(shlex::split).ok_or_else(|| io::Error::other(format!("{refused:?}")))?;
    let advised = CommandOutput::capture(project.engine(&[]).current_dir(&project.home).args(next).arg("--json"))?.report::<EmptyDeployment<[Holder; 1]>>(ExitCode::Ok)?;
    let retried = claim()?;
    assert_eq!((refused.status, advised, retried.status), (Ok(ExitCode::TempFail), held, Ok(ExitCode::TempFail)), "{claiming:?}: {} then {}", refused.stderr, retried.stderr);
    Ok(())
}

#[rstest]
#[case::unknown_command(HOSTS, &["deploy"], ExitCode::Usage)]
#[case::invalid_address(HOSTS, &["state", "unlock", "container/web"], ExitCode::Usage)]
#[case::undeclared_environment(HOSTS, &["plan", "staging", "--json"], ExitCode::DataErr)]
#[case::same_store("", &["state", "move", "--to", "local"], ExitCode::DataErr)]
#[case::store_without_conditions("", &["state", "move", "--to", r#"{"backblaze.b2":{"bucket":"studio"}}"#], ExitCode::DataErr)]
#[case::absent_program(HOSTS, &["exec", "app:web", "--", "./absent"], ExitCode::DataErr)]
#[case::store_without_a_credential(STORE, &["state", "inspect", "production", "--json"], ExitCode::NoPerm)]
fn failure_before_a_report_preserves_stdout(#[case] definition: &str, #[case] arguments: &[&str], #[case] status: ExitCode) -> io::Result<()> {
    let answer = Project::declaring(definition)?.engine(arguments).output()?;
    assert_matches!((ExitCode::try_from(answer.status), answer.stdout.as_slice(), answer.stderr.as_slice()), (Ok(code), [], [_, ..]) if code == status, "{arguments:?}");
    Ok(())
}

#[rstest]
#[case::state(&["state", "inspect", "production"], Some("state"))]
#[case::archives(&["backup", "list", "production"], None)]
fn a_supplier_refusal_sets_the_command_status(
    #[case] arguments: &[&str],
    #[case] state: Option<&str>,
    #[values(
        (StatusCode::UNAUTHORIZED, ExitCode::NoPerm),
        (StatusCode::FORBIDDEN, ExitCode::NoPerm),
        (StatusCode::TOO_MANY_REQUESTS, ExitCode::TempFail),
        (StatusCode::INTERNAL_SERVER_ERROR, ExitCode::Unavailable),
    )]
    (answer, status): (StatusCode, ExitCode),
) -> io::Result<()> {
    let (peer, _server) = http_refusal(answer)?;
    let store = |bucket: &str| format!(r#"{{ "s3Compatible": {{ bucket: "{bucket}", endpoint: "http://{peer}", region: "here" }} }}"#);
    let state = state.map_or_default(|bucket| format!("state: {},", store(bucket)));
    let project = Project::declaring(&format!(r#"{state} environments: [{{ id: "environment:production", backup: {{ store: {} }} }}]"#, store("archives")))?;
    let asked = project.engine(arguments).envs([("S3_ACCESS_KEY_ID", "trial"), ("S3_SECRET_ACCESS_KEY", "trial"), ("ZIRBANA_ROOT_KEY", StateKey::generate().expose_secret())]).output()?;
    assert_eq!(ExitCode::try_from(asked.status).map_err(io::Error::other)?, status, "{arguments:?} met {answer}: {asked:?}");
    Ok(())
}

#[rstest]
fn an_invalid_log_filter_stops_before_evaluation(#[values("text", "json")] progress: &str) -> io::Result<()> {
    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let answer = project.engine(&["plan", "--progress", progress, "--log", "zirbana=loud"]).output()?;
    assert_eq!((ExitCode::try_from(answer.status).map_err(io::Error::other)?, fs_err::exists(project.path("evaluated"))?), (ExitCode::Usage, false), "{progress} progress: {answer:?}");
    Ok(())
}

#[test]
fn an_input_deadline_returns_an_operation_failure_to_the_sdk() -> io::Result<()> {
    let (reader, _writer) = io::pipe()?;
    let answer = Project::new(&[])?.engine(&["--timeout", "1ms", "internal", "operation", "plan"]).stdin(reader).output()?;
    let outcome = zirbana::decoding::read::<OperationResult<Value>>(&answer.stdout);
    assert_matches!(
        (ExitCode::try_from(answer.status), outcome),
        (Ok(ExitCode::Ok), Ok(OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Retry, partial: None, run: None, .. }) })),
        "deadline while waiting for the SDK to finish writing: {answer:?}"
    );
    Ok(())
}

// --- [DEPLOYMENT]

#[test]
fn a_plan_leaves_the_project_and_the_home_as_they_were() -> io::Result<()> {
    let project = Project::declaring(HOSTS)?;
    let held = || [&project.folder, &project.home].into_iter().flat_map(WalkDir::new).map(|entry| Ok(entry?.into_path())).collect::<io::Result<BTreeSet<_>>>();
    let before = held()?;
    let local = project.engine(&["plan"]).output()?;
    let named = project.engine(&["plan", "production"]).output()?;
    assert_eq!(
        (ExitCode::try_from(local.status).map_err(io::Error::other)?, ExitCode::try_from(named.status).map_err(io::Error::other)?, held()?),
        (ExitCode::Ok, ExitCode::Unavailable, before),
        "{local:?}, {named:?}"
    );
    Ok(())
}

#[test]
fn a_failed_apply_retains_the_partial_report_without_changing_state() -> io::Result<()> {
    let project = Project::declaring(HOSTS)?;
    let applied = project.invoke::<ApplyReport>("apply", json!({"environment": "production"}))?;
    let (run, partial) = match &applied {
        OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Unavailable, run: Some(run), partial: Some(partial), .. }) } => (run, partial),
        other => return Err(io::Error::other(format!("expected a partial deployment, received {other:?}"))),
    };
    let ApplyReport::PartialPlan { environment: target, .. } = partial;
    let output = CommandOutput::capture(&mut project.engine(&["-q", "--progress", "json", "run", "follow", &run.id.to_string(), target.as_ref(), "--json"]))?;
    let followed = output.report::<RunReport>(ExitCode::Ok)?;
    let progress = output.stderr.lines().map(|line| zirbana::decoding::read::<Progress>(line.as_bytes())).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
    assert_matches!(progress.as_slice(), [Progress::Run { id, environment }, ..] if *id == run.id && environment == &run.environment, "following {run}");
    let retained = match &followed.status {
        RunState::Failed { failure: Failure { class: FailureClass::Unavailable, partial: Some(report), .. } } =>
            serde_path_to_error::deserialize::<_, ApplyReport>(report).map_err(io::Error::other)?,
        other => return Err(io::Error::other(format!("expected the retained failure of {run}, received {other:?}"))),
    };
    let inspected = CommandOutput::capture(&mut project.engine(&["state", "inspect", "production", "--json", "-vvvv"]))?.report::<EmptyDeployment<[Holder; 0]>>(ExitCode::Ok)?;
    assert_eq!((followed.run.id, &followed.run.environment, &retained, &inspected.environment), (run.id, &run.environment, partial, target), "after {applied:?}");
    Ok(())
}

// --- [STREAMS]

#[test]
fn a_nonzero_exit_reaches_the_sdk_with_both_command_streams() -> io::Result<()> {
    let project = Project::declaring(HOSTS)?;
    let code = u8::from(ExitCode::TempFail);
    let command = ["sh", "-c", r#"cat; printf %s "$PWD" >&2; exit "$1""#, "sh", &code.to_string()];
    let result = project.invoke::<Execution>("exec", json!({ "app": "app:web", "command": command, "stdin": project.home.path() }))?;
    let folder = fs_err::canonicalize(project.path("web"))?;
    assert_matches!(
        &result,
        OperationResult::Completed { result: Execution {
            exit_code: Some(status), signal: None, interruption: None,
            stdout: CapturedStream { value: CapturedText::Whole(output), omitted_bytes: 0 },
            stderr: CapturedStream { value: CapturedText::Whole(error), omitted_bytes: 0 },
        } } if *status == u32::from(code) && Path::new(output) == project.home.path() && Path::new(error) == folder,
        "child command {command:?}"
    );
    Ok(())
}

#[test]
fn logs_and_a_report_that_nobody_reads_keep_the_status_of_the_failure() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let status = Project::new(&[])?.probing(["probe", "tcp://127.0.0.1:1"]).arg("-vvvv").stderr(writer).stdout(Stdio::null()).status()?;
    assert_eq!(ExitCode::try_from(status).map_err(io::Error::other)?, ExitCode::Unavailable, "closed standard error after the probe failed");
    Ok(())
}

#[test]
fn a_closed_reader_and_a_read_only_destination_have_different_outcomes() -> io::Result<()> {
    let project = Project::declaring("")?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let write = |destination: Stdio| project.engine(&["config"]).stdout(destination).output();
    let left = write(writer.into())?;
    let unwritable = fs_err::File::open(project.path("backend.ts"))?.into_file();
    let denied = write(unwritable.into())?;
    assert_matches!(
        (ExitCode::try_from(left.status), left.stderr.as_slice(), ExitCode::try_from(denied.status), denied.stderr.as_slice()),
        (Ok(ExitCode::Ok), [], Ok(ExitCode::Unavailable), [_, ..]),
        "writing the configuration"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
#[rstest]
fn local_work_asks_this_computer_and_never_the_engine_docker_host_names(#[values("tcp", "ssh")] scheme: &str) -> io::Result<()> {
    let project = Project::declaring(r#"local: { containers: [{ id: "container:web", image: "busybox:1.37.0" }] }"#)?;
    let (here, elsewhere) = (UnixListener::bind(project.docker())?, TcpListener::bind(("127.0.0.1", 0))?);
    elsewhere.set_nonblocking(true)?;
    let named = format!("{scheme}://{}", elsewhere.local_addr()?);
    here.set_nonblocking(true)?;
    let ended = project.engine(&["--timeout", "2s", "plan"]).env("DOCKER_HOST", named).env("XDG_RUNTIME_DIR", project.home.path()).output()?;
    let _asking = here.accept()?;
    let asked = elsewhere.accept().map(drop).map_err(|error| error.kind());
    assert_eq!((ExitCode::try_from(ended.status).map_err(io::Error::other)?, asked), (ExitCode::TempFail, Err(io::ErrorKind::WouldBlock)), "{ended:?}");
    Ok(())
}
