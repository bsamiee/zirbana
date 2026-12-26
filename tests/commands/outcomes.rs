use core::error::Error;
#[cfg(target_os = "linux")]
use std::net::TcpListener;
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixListener;
use std::process::Stdio;
use std::{collections::BTreeSet, io};

use rstest::rstest;
use rustix::io::Errno;
use secrecy::ExposeSecret;
use uuid::Uuid;
use walkdir::WalkDir;
use zirbana::{literal, reference::Segment};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::retirement::{Difference, RemovalError, Selection};
use zirbana_deployment::rollback::RestoreError;
use zirbana_provisioning::execution::{ChangeError, Fault};
use zirbana_state::StateKey;

use super::{CommandOutput, Project, http_refusal, parse_json};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOSTS: &str = r#"apps: [{ id: "app:web", source: { node: { path: "./web" } } }],
    environments: [{ id: "environment:production", machines: [{ id: "machine:web", capacity: { ssh: { host: "203.0.113.7" } } }] }]"#;

const STORE: &str = r#"state: { "s3Compatible": { bucket: "studio", endpoint: "http://127.0.0.1:1", region: "here" } }"#;

const PROBE: [&str; 11] = ["telemetry", "probe", "tcp://127.0.0.1:1", "--name", "cart", "--location", "office", "--namespace", "tools", "--environment", "production"];

fn unsettled(fault: Fault) -> DeploymentError { ChangeError { address: Segment::Machine(literal!(Name, "web")).into(), request: Some(Uuid::nil()), fault }.into() }

fn removal(selection: Selection) -> DeploymentError { RemovalError::Stale { difference: Difference::Observed, selection }.into() }

fn obsolete(data: &[&str]) -> Selection { Selection::Obsolete { data: data.iter().map(|&named| named.to_owned()).collect() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::order_without_an_answer(unsettled(Fault::Unresolved("no answer".to_owned())), "state inspect production")]
#[case::order_of_a_former_definition(unsettled(Fault::Open), "state repair production")]
#[case::plan_of_an_older_state(unsettled(Fault::Stale), "plan production")]
#[case::removal_of_an_older_state(removal(obsolete(&[])), "destroy production")]
#[case::removal_of_named_data(removal(obsolete(&["app:shop/database:db", "bucket:media"])), "destroy production --delete app:shop/database:db --delete bucket:media")]
#[case::removal_of_the_workloads(removal(Selection::Workloads), "destroy production --workloads")]
#[case::rollback_of_an_older_state(RestoreError::Changed(literal!(Name, "production")).into(), "state history production")]
#[case::archive(DeploymentError::IncompleteBackup, "backup list production")]
fn the_command_a_failure_advises_runs_as_printed(#[case] failure: DeploymentError, #[case] command: &str) -> Result<(), Box<dyn Error>> {
    let advised = failure.at(Segment::Environment(literal!(Name, "production"))).advice().ok_or("no advice")?.to_string();
    let answer = CommandOutput::capture(Project::declaring(HOSTS)?.engine(&[]).args(advised.split(' ')))?;
    assert_eq!((advised.as_str(), answer.status == Some(64)), (command, false), "{}", answer.stderr);
    Ok(())
}

#[rstest]
#[case::unknown_command(HOSTS, &["deploy"], 64)]
#[case::unknown_log_filter(HOSTS, &["plan", "--log", "zirbana=loud"], 64)]
#[case::argument_out_of_grammar(HOSTS, &["state", "unlock", "container/web"], 64)]
#[case::undeclared_environment(HOSTS, &["plan", "staging"], 65)]
#[case::same_store("", &["state", "move", "--to", "local"], 65)]
#[case::store_without_conditions("", &["state", "move", "--to", r#"{"backblaze.b2":{"bucket":"studio"}}"#], 65)]
#[case::absent_program(HOSTS, &["exec", "app:web", "--", "./absent"], 65)]
#[case::unresolved_plan(HOSTS, &["plan", "production"], 69)]
#[case::endpoint_that_is_down("", &PROBE, 69)]
#[case::store_without_a_credential(STORE, &["state", "inspect", "production"], 77)]
fn a_failure_states_its_class_and_reads_alike_as_text_and_as_json(#[case] definition: &str, #[case] arguments: &[&str], #[case] status: i32) -> io::Result<()> {
    let project = Project::declaring(definition)?;
    let text = CommandOutput::capture(&mut project.engine(arguments))?;
    assert_eq!((text.status, text.stderr.starts_with("error: ")), (Some(status), true), "{text:?}");
    if status != 64 && arguments.first() != Some(&"exec") {
        let json = CommandOutput::capture(project.engine(arguments).arg("--json"))?;
        assert_eq!((json.status, &json.stderr, json.stdout.is_empty()), (text.status, &text.stderr, text.stdout.is_empty()));
    }
    Ok(())
}

#[rstest]
fn what_a_supplier_answers_decides_the_status_whichever_request_met_it(
    #[values(&["state", "inspect", "production"], &["backup", "list", "production"])] arguments: &[&str],
    #[values(("401 Unauthorized", 77), ("403 Forbidden", 77), ("429 Too Many Requests", 75), ("500 Internal Server Error", 69))] (answer, status): (&'static str, i32),
) -> io::Result<()> {
    let peer = http_refusal(answer)?;
    let store = |bucket: &str| format!(r#"{{ "s3Compatible": {{ bucket: "{bucket}", endpoint: "http://{peer}", region: "here" }} }}"#);
    let state = if arguments.first() == Some(&"state") { format!("state: {},", store("state")) } else { String::new() };
    let project = Project::declaring(&format!(r#"{state} environments: [{{ id: "environment:production", backup: {{ store: {} }} }}]"#, store("archives")))?;
    let asked = project.engine(arguments).envs([("S3_ACCESS_KEY_ID", "trial"), ("S3_SECRET_ACCESS_KEY", "trial"), ("ZIRBANA_ROOT_KEY", StateKey::generate().expose_secret())]).output();
    let ended = CommandOutput::from(asked?);
    assert_eq!(ended.status, Some(status), "{arguments:?} met {answer}: {}", ended.stderr);
    Ok(())
}

#[rstest]
#[case::undeclared(&["plan"])]
#[case::named(&["plan", "production"])]
#[case::claims(&["state", "unlock", "production"])]
#[case::history(&["telemetry", "retention"])]
#[case::files(&["generate"])]
fn standard_output_holds_the_answer_alone(#[case] arguments: &[&str]) -> io::Result<()> {
    let project = Project::declaring(HOSTS)?;
    let answer = CommandOutput::capture(project.engine(arguments).args(["--json", "-vvvv"]))?;
    parse_json(&answer.stdout).map(drop)
}

#[test]
fn a_request_with_a_wrong_argument_evaluates_no_definition() -> io::Result<()> {
    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let answer = CommandOutput::capture(&mut project.engine(&["plan", "--log", "zirbana=loud"]))?;
    assert_eq!((answer.status, fs_err::exists(project.path("evaluated"))?), (Some(64), false), "{}", answer.stderr);
    Ok(())
}

#[test]
fn a_plan_leaves_the_project_and_the_home_as_they_were() -> io::Result<()> {
    let project = Project::declaring(HOSTS)?;
    let held = || [&project.folder, &project.home].into_iter().flat_map(WalkDir::new).map(|entry| Ok(entry?.into_path())).collect::<io::Result<BTreeSet<_>>>();
    let before = held()?;
    let local = CommandOutput::capture(&mut project.engine(&["plan"]))?;
    let named = CommandOutput::capture(&mut project.engine(&["plan", "production"]))?;
    assert_eq!((local.status, named.status, held()?), (Some(0), Some(69), before), "{local:?}, {named:?}");

    let inspect = || CommandOutput::capture(&mut project.engine(&["state", "inspect", "production", "--json"]));
    let state = inspect()?;
    assert_eq!(state.status, Some(0), "{state:?}");
    let applied = CommandOutput::capture(&mut project.engine(&["apply", "production", "--json"]))?;
    let partial = parse_json(&applied.stdout)?;
    let run = applied
        .stderr
        .strip_prefix("error: run ")
        .and_then(|failure| failure.split_once(": "))
        .map(|(id, _)| id)
        .ok_or_else(|| io::Error::other(format!("expected the identity of the failed run, got {}", applied.stderr)))?;
    let followed = CommandOutput::capture(&mut project.engine(&["run", "follow", run, "production", "--json"]))?;
    let recorded = parse_json(&followed.stdout)?;
    assert_eq!((applied.status, followed.status, recorded.pointer("/status/state").and_then(serde_json::Value::as_str)), (Some(69), Some(0), Some("failed")), "{applied:?}, {followed:?}");
    assert_eq!(recorded.pointer("/status/failure/partial/kind").and_then(serde_json::Value::as_str), Some("partialPlan"));
    assert_eq!(recorded.pointer("/status/failure/partial/value"), Some(&partial));
    assert_eq!(inspect()?, state);
    Ok(())
}

#[test]
fn logs_and_a_report_that_nobody_reads_keep_the_status_of_the_failure() -> io::Result<()> {
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let status = Project::new(&[])?.engine(&PROBE).arg("-vvvv").stderr(writer).stdout(Stdio::null()).status()?;
    assert_eq!(status.code(), Some(69));
    Ok(())
}

#[test]
fn a_reader_that_left_ends_a_command_as_a_success_and_a_full_disk_does_not() -> io::Result<()> {
    let project = Project::declaring(r#"local: { daemons: [{ id: "daemon:exporter", command: ["exporter", "a".repeat(200_000)] }] }"#)?;
    let (reader, writer) = io::pipe()?;
    drop(reader);
    let left = CommandOutput::from(project.engine(&["config"]).stdout(writer).stderr(Stdio::piped()).spawn()?.wait_with_output()?);
    assert_eq!((left.status, left.stderr.as_str()), (Some(0), ""));
    let unwritable = fs_err::File::open(project.path("backend.ts"))?.into_file();
    let full = CommandOutput::from(project.engine(&["config"]).stdout(unwritable).stderr(Stdio::piped()).spawn()?.wait_with_output()?);
    assert_eq!((full.status, full.stderr.contains(&io::Error::from(Errno::BADF).to_string())), (Some(69), true), "{}", full.stderr);
    Ok(())
}

#[cfg(target_os = "linux")]
#[rstest]
fn local_work_asks_this_computer_and_never_the_engine_docker_host_names(#[values("tcp", "ssh")] scheme: &str) -> io::Result<()> {
    let project = Project::declaring(r#"local: { containers: [{ id: "container:web", image: "busybox:1.37.0" }] }"#)?;
    let (here, elsewhere) = (UnixListener::bind(project.docker())?, TcpListener::bind(("127.0.0.1", 0))?);
    elsewhere.set_nonblocking(true)?;
    let named = format!("{scheme}://{}", elsewhere.local_addr()?);
    let engine = project.engine(&["--timeout", "2s", "plan"]).env("DOCKER_HOST", named).env("XDG_RUNTIME_DIR", project.home.path()).stderr(Stdio::piped()).spawn()?;
    let _asking = here.accept()?;
    let ended = CommandOutput::from(engine.wait_with_output()?);
    let asked = elsewhere.accept().map(drop).map_err(|error| error.kind());
    assert_eq!((ended.status, asked), (Some(75), Err(io::ErrorKind::WouldBlock)), "{}", ended.stderr);
    Ok(())
}
