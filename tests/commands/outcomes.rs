#[cfg(target_os = "linux")]
use core::time::Duration;
use core::{assert_matches, error::Error, iter};
#[cfg(target_os = "linux")]
use std::net::TcpListener;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Stdio;
use std::{collections::BTreeSet, io};

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sysexits::ExitCode;
use walkdir::WalkDir;
use zirbana::names::Name;
use zirbana_deployment::FailureClass;
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::plan::drift;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::{CapturedStream, CapturedText, Execution, Failure, OperationResult};
use zirbana_state::Holder;

#[cfg(target_os = "linux")]
use super::given_time;
use super::{CommandOutput, Project, document};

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

fn hosts() -> Value {
    json!({
        "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } } }],
        "environments": [{ "id": "environment:production", "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "203.0.113.7" } } }] }]
    })
}

fn storing(bucket: &str) -> Value { json!({ "state": { "s3Compatible": { "bucket": bucket, "endpoint": "http://127.0.0.1:1", "region": "here" } } }) }

fn production() -> Value { json!({ "environments": [{ "id": "environment:production" }] }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [FAILURES]

#[rstest]
#[case::adoption(hosts(), &["state", "adopt", "production", "machine:web"], None)]
#[case::whole_environment(production(), &["apply", "production"], None)]
#[case::compiled_definition(production(), &["apply", "production"], Some("team's definition.json"))]
#[tokio::test]
async fn claim_advice_preserves_the_holder_and_refuses_a_retry(#[case] definition: Value, #[case] claiming: &[&str], #[case] compiled: Option<&str>) -> Result<(), Box<dyn Error>> {
    let (folder, definition) = ("-team's checkout", document(&definition));
    let evaluated = compiled.map_or_else(|| format!("export default {definition};"), |_| "throw new Error('the definition of the folder');".to_owned());
    let project = Project::new(&[("backend.ts", &evaluated)])?;
    fs_err::os::unix::fs::symlink(project.folder.path(), project.home.path().join(folder))?;
    compiled.map(|file| fs_err::write(project.home.path().join(file), &definition)).transpose()?;
    let options = iter::chain([format!("--directory={folder}")], compiled.map(|file| format!("--definition={file}"))).collect::<Vec<_>>();
    let _claim = project.claim("production").await?;
    let run = |arguments: &[&str], options: &[String]| CommandOutput::capture(project.engine(arguments).current_dir(&project.home).args(options).env("ZIRBANA_MACHINE_WEB_KEY", "trial"));
    let held = run(&["state", "inspect", "production", "--json"], &options)?.report::<EmptyDeployment<[Holder; 1]>>(ExitCode::Ok)?;
    let refused = run(claiming, &options)?;
    let next = refused.stderr.lines().find_map(|line| line.strip_prefix("next: zirbana ")).and_then(shlex::split).ok_or_else(|| io::Error::other(format!("{refused:?}")))?;
    let advised = run(&[], &iter::chain(next, ["--json".to_owned()]).collect::<Vec<_>>())?.report::<EmptyDeployment<[Holder; 1]>>(ExitCode::Ok)?;
    let retried = run(claiming, &options)?;
    assert_eq!((refused.status, advised, retried.status), (Ok(ExitCode::TempFail), held, Ok(ExitCode::TempFail)), "{claiming:?}: {} then {}", refused.stderr, retried.stderr);
    Ok(())
}

#[rstest]
#[case::unknown_command(hosts(), &["deploy"], ExitCode::Usage)]
#[case::invalid_address(hosts(), &["state", "unlock", "container/web"], ExitCode::Usage)]
#[case::undeclared_environment(hosts(), &["plan", "staging", "--json"], ExitCode::DataErr)]
#[case::same_store(json!({}), &["state", "move", "--to", "local"], ExitCode::DataErr)]
#[case::store_without_conditions(json!({}), &["state", "move", "--to", r#"{"backblaze.b2":{"bucket":"studio"}}"#], ExitCode::DataErr)]
#[case::absent_program(hosts(), &["exec", "app:web", "--", "./absent"], ExitCode::DataErr)]
#[case::store_without_a_credential(storing("studio"), &["state", "inspect", "production", "--json"], ExitCode::NoPerm)]
fn failure_before_a_report_preserves_stdout(#[case] definition: Value, #[case] arguments: &[&str], #[case] status: ExitCode) -> io::Result<()> {
    let answer = Project::declaring(&definition)?.engine(arguments).output()?;
    assert_matches!((ExitCode::try_from(answer.status), answer.stdout.as_slice(), answer.stderr.as_slice()), (Ok(code), [], [_, ..]) if code == status, "{arguments:?}");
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
    let project = Project::declaring(&hosts())?;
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
    let project = Project::declaring(&hosts())?;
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
    let project = Project::declaring(&hosts())?;
    let code = u8::from(ExitCode::TempFail);
    let command = ["sh", "-c", r#"cat; printf %s "$PWD" >&2; exit "$1""#, "sh", &code.to_string()];
    let result = project.invoke::<Execution>("exec", json!({ "program": "app:web", "command": command, "stdin": project.home.path() }))?;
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
    let project = Project::declaring(&json!({}))?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let write = |destination: Stdio| project.engine(&["config"]).stdout(destination).output();
    let left = write(writer.into())?;
    let unwritable = fs_err::File::open(project.path("backend.json"))?.into_file();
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
#[tokio::test]
async fn local_work_asks_this_computer_and_never_the_engine_docker_host_names(#[values("tcp", "ssh")] scheme: &str) -> io::Result<()> {
    let project = Project::declaring(&json!({ "local": { "containers": [{ "id": "container:web", "image": "busybox:1.37.0" }] } }))?;
    let (here, elsewhere) = (UnixListener::bind(project.docker())?, TcpListener::bind(("127.0.0.1", 0))?);
    here.set_nonblocking(true)?;
    elsewhere.set_nonblocking(true)?;
    let named = format!("{scheme}://{}", elsewhere.local_addr()?);
    let planning = async |limit: Duration| {
        let ended = CommandOutput::capture(project.engine_within(limit, &["plan"]).env("DOCKER_HOST", &named).env("XDG_RUNTIME_DIR", project.home.path()))?;
        match here.accept() {
            Err(unasked) if unasked.kind() == io::ErrorKind::WouldBlock => Ok(None),
            asked => asked.map(|_| Some(ended)),
        }
    };
    let ended = given_time(planning).await?;
    let asked = elsewhere.accept().map(drop).map_err(|error| error.kind());
    assert_eq!((&ended.status, asked), (&Ok(ExitCode::TempFail), Err(io::ErrorKind::WouldBlock)), "{ended:?}");
    Ok(())
}
