use core::assert_matches;
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use rstest::rstest;
use serde_json::{Map, Value, json};
use sysexits::ExitCode;
use tokio::net::{TcpListener, UnixListener};
use walkdir::{DirEntry, WalkDir};
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, app, backend, container, environment, local, machine, node, s3_compatible, ssh};
use zirbana_deployment::host::progress::Progress;
use zirbana_deployment::inspection::Inspection;
use zirbana_deployment::releases::runs::{RunReport, RunState};
use zirbana_deployment::requests::Operation;
use zirbana_deployment::requests::releases::{Apply, Plan};
use zirbana_deployment::{Failure, FailureClass};
use zirbana_state::{Files, Partition, Scope};
use zirbana_state_tests::holder;

use super::{Invocation, Project, WITHIN, failure, hurried, unread};

// --- [FIXTURES] ------------------------------------------------------------------------

fn hosts() -> Backend { backend("tools").apps(app("web", node("./web"))).environments(environment("production").machines(machine("web", ssh("127.0.0.1").port(1)))) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [FAILURES]

#[rstest]
#[case::unknown_command(hosts(), &["deploy"], ExitCode::Usage)]
#[case::unknown_log_filter(hosts(), &["plan", "--log", "zirbana=loud"], ExitCode::Usage)]
#[case::undeclared_environment(hosts(), &["plan", "staging", "--json"], ExitCode::DataErr)]
#[case::same_store(backend("tools"), &["state", "move", "--to", "local"], ExitCode::DataErr)]
#[case::store_without_conditions(backend("tools"), &["state", "move", "--to", r#"{"backblaze.b2":{"bucket":"studio"}}"#], ExitCode::DataErr)]
#[case::absent_program(hosts(), &["exec", "app:web", "--", "./absent"], ExitCode::DataErr)]
#[case::store_without_a_credential(backend("tools").state(s3_compatible("studio", "http://127.0.0.1:1", "here")), &["state", "inspect", "production", "--json"], ExitCode::NoPerm)]
#[tokio::test]
async fn a_failure_before_a_report_leaves_nothing_on_stdout(#[case] declared: Backend, #[case] arguments: &[&str], #[case] status: ExitCode) -> Outcome {
    Project::declaring(&declared)?.engine(arguments).start()?.unanswered(status).await.map(drop)
}

#[tokio::test]
async fn an_input_deadline_returns_an_operation_failure_to_the_sdk() -> Outcome {
    let (reader, _writer) = io::pipe()?;
    let ended = failure::<Value>(Project::new(&[])?.engine(&["--timeout", "1ms", "internal", "operation", Plan::ID]).stdin(reader).start()?.answer().await?)?;
    assert_matches!(ended, Failure { class: FailureClass::Retry, partial: None, run: None, .. });
    Ok(())
}

// --- [DEPLOYMENT]

#[tokio::test]
async fn a_plan_leaves_the_project_and_the_home_as_they_were() -> Outcome {
    let project = Project::declaring(&hosts())?;
    let held = || [&project.folder, &project.home].into_iter().flat_map(WalkDir::new).map(|entry| entry.map(DirEntry::into_path)).collect::<Result<BTreeSet<_>, _>>();
    let before = held()?;
    project.engine(&["plan"]).text().await?;
    let told = project.engine(&["plan", "production"]).refused(ExitCode::DataErr).await?;
    assert_eq!(held()?, before, "{told}");
    Ok(())
}

#[tokio::test]
async fn a_failed_apply_retains_the_partial_report_without_changing_state_and_says_when_nobody_can_read_that_state() -> Outcome {
    let project = Project::declaring(&hosts())?;
    let applied = failure::<Map<String, Value>>(project.invoke(Apply::ID, &json!({ "environment": "production" })).await?)?;
    let run = applied.run.ok_or_else(|| format!("no run in {}", applied.message))?;
    let kind = applied.partial.as_ref().and_then(|partial| partial.get("kind")?.as_str());
    assert_eq!((applied.class, kind), (FailureClass::Refused, Some("partialPlan")), "{}", applied.message);

    let output = project.engine(&["-q", "--progress", "json", "run", "follow", &run.id.to_string(), "production", "--json"]).within(WITHIN).await?;
    let progress = str::from_utf8(&output.stderr)?.lines().map(|line| read::<Progress>(line.as_bytes())).collect::<Result<Vec<_>, _>>()?;
    assert_matches!(progress.as_slice(), [Progress::Run { id, environment }, ..] if *id == run.id && *environment == run.environment, "following {run}");
    output.status.exit_ok()?;
    let followed = read::<RunReport>(&output.stdout)?;
    let RunState::Failed { failure: retained } = &followed.status else { return Err(format!("{run} has not failed: {followed:?}").into()) };
    assert_eq!((followed.run.id, retained.class, retained.partial.as_ref().and_then(Value::as_object)), (run.id, FailureClass::Refused, applied.partial.as_ref()));
    let inspected = project.engine(&["state", "inspect", "production", "-vvvv"]).answer::<Inspection>().await?;
    assert_matches!((inspected.holders.as_slice(), &inspected.state), ([], None), "{inspected:?}");

    let (production, writer) = (Partition { store: Arc::new(Files::new(project.state_folder("production")?)), root: "tools/production".into(), .. }, holder("another engine"));
    let address = "app:web".parse::<Address>()?;
    production.claim::<Address, Value>(Scope::everything(), &writer).await?.during(async |claim| claim.set(address, Some(json!({ "shape": 2 }))).await).await?;
    let unread = failure::<Value>(project.invoke(Apply::ID, &json!({ "environment": "production" })).await?)?;
    assert_eq!((unread.run.is_some(), unread.message.contains("unknown field `shape`")), (true, true), "a run whose state nobody can read says why: {}", unread.message);
    Ok(())
}

// --- [STREAMS]

#[tokio::test]
async fn a_reader_that_left_changes_no_status_and_a_destination_that_takes_nothing_does() -> Outcome {
    let project = Project::declaring(&backend("tools"))?;
    let failed = project.probing(&["probe", "tcp://127.0.0.1:1", "-vvvv"]).stderr(unread()?).within(WITHIN).await?;
    assert_eq!(ExitCode::try_from(failed.status), Ok(ExitCode::Unavailable), "nobody reads the logs of the failure: {failed:?}");
    let ignored = project.engine(&["config"]).stdout(unread()?).within(WITHIN).await?;
    assert_eq!((ExitCode::try_from(ignored.status)?, ignored.stderr.as_slice()), (ExitCode::Ok, [].as_slice()), "nobody reads the answer: {ignored:?}");
    let unwritable = fs_err::File::open(project.path("backend.json"))?.into_file();
    project.engine(&["config"]).stdout(unwritable).refused(ExitCode::Unavailable).await.map(drop)
}

// --- [DOCKER]

#[rstest]
#[tokio::test]
#[cfg_attr(target_os = "macos", ignore = "macOS runs Docker in a guest of its own")]
async fn local_work_asks_this_computer_and_never_the_engine_docker_host_names(#[values("tcp", "ssh")] scheme: &str) -> Outcome {
    let project = Project::declaring(&backend("tools").local(local().containers(container("web", "busybox:1.37.0"))))?;
    let (here, elsewhere) = (UnixListener::bind(project.docker())?, TcpListener::bind("127.0.0.1:0").await?);
    let mut planning = project.engine(&["plan"]);
    planning.env("DOCKER_HOST", format!("{scheme}://{}", elsewhere.local_addr()?)).env("XDG_RUNTIME_DIR", project.home.path());
    let (_, waiting, _asked) = hurried(&mut planning, || here.accept()).await?;
    let refusal = waiting.unanswered(ExitCode::TempFail).await?;
    let asked = elsewhere.into_std()?.accept().map(drop).map_err(|error| error.kind());
    assert_eq!(asked, Err(ErrorKind::WouldBlock), "{refusal}");
    Ok(())
}
