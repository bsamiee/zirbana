use core::num::NonZero;

use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::app::process::{Attempts, Ready, Restart, Start, Stop, Supervision};
use zirbana::daemon::Scope;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError};
use zirbana::quantities::Duration;
use zirbana::reference::Id;
use zirbana_placement::placement::{Candidates, Placement, placed};
use zirbana_placement::resources::{Os, Resources, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::{assert_refused, decode};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Value(#[from] InvalidValue),
    #[error("a case meant to resolve is refused, first {}", .0.first())]
    Resolved(NEVec<Refusal>),
    #[error("a case states no environment, or more than one")]
    Environments,
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn search(fields: &str) -> Result<Document, DocumentError> {
    decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:search","image":"busybox:1.37.0"{fields}}}]}}}}"#))
}

fn sync(fields: &str) -> Result<Document, DocumentError> {
    decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}},{{"id":"daemon:net","command":["net"]}}]}}}}"#))
}

fn machine(fields: &str) -> Result<Document, DocumentError> {
    decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","hosted":[{{"cloudflare.objectStorage":{{}}}},{{"doppler.project":{{}}}}],"environments":[{{"id":"environment:production",
        "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}}]{fields}}}]}}"#
    ))
}

fn placed_alone(document: &Document) -> Result<Result<Placement<Candidates, Candidates>, NEVec<Refusal>>, Failure> {
    match document.environments.as_slice() {
        [environment] => Ok(placed(document, environment, &NativeNames::default())),
        _ => Err(Failure::Environments),
    }
}

fn fields<'field>(id: &'field str, fields: &[&'field str]) -> Vec<String> { fields.iter().map(|field| format!("`{id}` {field}")).collect() }

#[track_caller]
fn assert_fields<T>(outcome: Result<T, NEVec<Refusal>>, want: &[String], context: &str) { assert_refused(outcome, &want.iter().map(String::as_str).collect::<Vec<_>>(), context); }

const fn kept(start: Start, restart: Restart) -> Supervision<Start, Restart, NonZero<u16>> {
    Supervision { start, restart, attempts: Attempts::Unlimited, ready: None, stop: Stop { signal: None, within: Duration::from_secs(const { NonZero::new(10).unwrap() }) } }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTAINERS]

#[rstest]
#[case::login(r#","keep":{"start":"login"}"#, &["keep.start"])]
#[case::never_beside_the_default_boot(r#","keep":{"restart":"never"}"#, &["keep.start"])]
#[case::count_beside_the_default_always(r#","keep":{"attempts":3}"#, &["keep.attempts"])]
#[case::notify(r#","keep":{"ready":"notify"}"#, &["keep.ready"])]
#[case::request_naming_no_port_of_a_container_stating_none(r#","keep":{"ready":{"http":"/health"}}"#, &["keep.ready"])]
#[case::independent_fields(r#","keep":{"start":"login","attempts":3,"ready":"notify"}"#, &["keep.start", "keep.attempts", "keep.ready"])]
fn docker_refuses_of_a_container_on_either_host_what_it_cannot_honor(#[case] fields: &str, #[case] faults: &[&str], #[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    assert_fields(resolved(&search(fields)?, system, &NativeNames::default()), &self::fields("container:search", faults), &format!("container fields {fields} on {system:?}"));
    Ok(())
}

#[rstest]
#[case::stable_by_default("", "boot", "always", None, Value::Null, None)]
#[case::expiring(r#","lifetime":{"expiring":{"time":"2d"}}"#, "boot", "always", None, Value::Null, None)]
#[case::ephemeral(r#","lifetime":"ephemeral""#, "manual", "never", None, Value::Null, None)]
#[case::counted_restart_and_stop_signal(r#","keep":{"start":"manual","restart":"on-failure","attempts":3,"stop":{"signal":"INT"}}"#, "manual", "on-failure", Some(3), Value::Null, Some("INT"))]
#[case::short_tcp(r#","keep":{"ready":{"tcp":7700,"within":"500ms"}}"#, "boot", "always", None, json!({"tcp":7700,"within":"500ms"}), None)]
#[case::long_exec(r#","keep":{"ready":{"exec":["test","-e","/run/a b"],"within":"105d"}}"#, "boot", "always", None, json!({"exec":["test","-e","/run/a b"],"within":"2520h"}), None)]
#[case::stable_with_a_stated_start_and_implicit_probe_port(
    r#","port":8743,"keep":{"start":"manual","ready":{"http":"/health?full=1","within":"PT3S"}}"#,
    "manual", "always", None, json!({"http":":8743/health?full=1","within":"3s"}), None
)]
#[case::explicit_probe_port_wins(
    r#","port":8743,"keep":{"start":"manual","ready":{"http":":8744/health?full=0","within":"PT3S"}}"#,
    "manual", "always", None, json!({"http":":8744/health?full=0","within":"3s"}), None
)]
fn container_policy_keeps_start_restart_and_the_resolved_probe(
    #[case] fields: &str,
    #[case] start: &str,
    #[case] restart: &str,
    #[case] attempts: Option<u32>,
    #[case] ready: Value,
    #[case] signal: Option<&str>,
) -> Result<(), Failure> {
    let Resources { containers, daemons: _, instances: _ } = resolved(&search(fields)?, Os::Linux, &NativeNames::default()).map_err(Failure::Resolved)?;
    let mut expected = json!({"start":start,"restart":restart,"attempts":attempts.map_or_else(|| json!("unlimited"), |count| json!(count)),"stop":{"within":"10s"}});
    expected.as_object_mut().into_iter().for_each(|keep| keep.extend((!ready.is_null()).then(|| ("ready".to_owned(), ready.clone()))));
    expected.pointer_mut("/stop").and_then(Value::as_object_mut).into_iter().for_each(|stop| stop.extend(signal.map(|signal| ("signal".to_owned(), json!(signal)))));
    let got = containers.iter().map(|container| serde_json::to_value(&container.keep)).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(got, [expected], "container fields {fields}");
    Ok(())
}

// --- [DAEMONS]

#[rstest]
#[case::user_scope_by_default("", Scope::User, Start::Login)]
#[case::system_scope_stated(r#","scope":"system""#, Scope::System, Start::Boot)]
#[case::manual_start_stated(r#","keep":{"start":"manual"}"#, Scope::User, Start::Manual)]
fn daemon_of_this_computer_runs_as_its_user_from_login_and_restarts_on_failure(#[case] fields: &str, #[case] scope: Scope, #[case] start: Start) -> Result<(), Failure> {
    let Resources { containers: _, daemons, instances: _ } = resolved(&sync(fields)?, Os::Linux, &NativeNames::default()).map_err(Failure::Resolved)?;
    let id = Id::try_from(Name::try_new("sync")?)?;
    let got = daemons.into_iter().find(|daemon| daemon.id == id).map(|daemon| (daemon.scope, daemon.keep));
    assert_eq!(got, Some((scope, kept(start, Restart::OnFailure))), "daemon fields {fields}");
    Ok(())
}

#[rstest]
#[case::system_scope_by_default("", Scope::System, Start::Boot)]
#[case::user_scope_stated(r#","scope":"user""#, Scope::User, Start::Login)]
fn daemon_of_a_machine_runs_under_system_scope_from_boot_unless_it_states_its_users(#[case] fields: &str, #[case] scope: Scope, #[case] start: Start) -> Result<(), Failure> {
    let document = machine(&format!(r#","daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}}]"#))?;
    let Placement { resources: Resources { daemons, .. }, .. } = placed_alone(&document)?.map_err(Failure::Resolved)?;
    let got = daemons
        .iter()
        .map(|daemon| (daemon.id.name().as_ref(), daemon.scope, &daemon.keep, daemon.on.machines.iter().map(|machine| machine.name().as_ref()).collect::<Vec<_>>(), daemon.on.count()))
        .collect::<Vec<_>>();
    assert_eq!(got, [("sync", scope, &kept(start, Restart::OnFailure), vec!["web"], 1)], "daemon fields {fields}");
    Ok(())
}

#[rstest]
#[case::boot_under_the_default_user_scope(r#","keep":{"start":"boot"}"#, &["keep.start"], &["keep.start"])]
#[case::login_under_system_scope(r#","scope":"system","keep":{"start":"login"}"#, &["keep.start"], &["keep.start"])]
#[case::user_under_user_scope(r#","user":"backup""#, &["user"], &["user"])]
#[case::user_under_system_scope(r#","scope":"system","user":"backup""#, &[], &[])]
#[case::request_naming_no_port(r#","keep":{"ready":{"http":"/metrics"}}"#, &["keep.ready"], &["keep.ready"])]
#[case::request_naming_a_port(r#","keep":{"ready":{"http":":9100/metrics"}}"#, &[], &[])]
#[case::notify(r#","keep":{"ready":"notify"}"#, &["keep.ready"], &[])]
#[case::count(r#","keep":{"attempts":3}"#, &["keep.attempts"], &[])]
#[case::signal_other_than_term(r#","keep":{"stop":{"signal":"INT"}}"#, &["keep.stop.signal"], &[])]
#[case::term(r#","keep":{"stop":{"signal":"TERM"}}"#, &[], &[])]
#[case::command_probe_within_under_a_millisecond(r#","keep":{"ready":{"exec":["sync","--check"],"within":"999us"}}"#, &[], &[])]
#[case::memory(r#","limits":{"memory":"1GiB"}"#, &["limits.memory"], &[])]
#[case::processors(r#","limits":{"cpus":2}"#, &["limits.cpus"], &[])]
#[case::open_files_under_system_scope(r#","scope":"system","limits":{"files":4096}"#, &["limits.files"], &[])]
#[case::open_files_under_user_scope(r#","limits":{"files":4096}"#, &[], &[])]
#[case::after(r#","after":["daemon:net"]"#, &["after"], &[])]
#[case::dependency_from_a_different_scope(r#","scope":"system","after":["daemon:net"]"#, &["after"], &["after"])]
#[case::log_files(r#","logs":{"maxFiles":1}"#, &[], &["logs"])]
#[case::every_field_launchd_refuses_at_once(
    r#","scope":"system","limits":{"memory":"1GiB","cpus":2,"files":4096},"keep":{"attempts":3,"ready":"notify","stop":{"signal":"HUP"}}"#,
    &["keep.attempts", "keep.ready", "keep.stop.signal", "limits.memory", "limits.cpus", "limits.files"],
    &[]
)]
fn each_supervisor_refuses_of_a_daemon_what_it_cannot_honor(#[case] fields: &str, #[case] launchd: &[&str], #[case] systemd: &[&str]) -> Result<(), Failure> {
    let document = sync(fields)?;
    assert_fields(resolved(&document, Os::Macos, &NativeNames::default()), &self::fields("daemon:sync", launchd), &format!("daemon fields {fields} under launchd"));
    assert_fields(resolved(&document, Os::Linux, &NativeNames::default()), &self::fields("daemon:sync", systemd), &format!("daemon fields {fields} under systemd"));
    Ok(())
}

#[test]
fn machine_refuses_a_container_by_docker_and_a_daemon_by_systemd() -> Result<(), Failure> {
    let things = concat!(
        r#","containers":[{"id":"container:search","image":"busybox:1.37.0","keep":{"start":"login"}}],"#,
        r#""daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"memory":"1GiB"},"keep":{"start":"login"}}]"#
    );
    let want = ["`container:search` keep.start", "`daemon:sync` keep.start"];
    assert_refused(placed_alone(&machine(things)?)?, &want, "a container starting at login and a system daemon at login, its memory limit honored");
    Ok(())
}

#[rstest]
#[case::notify("\"notify\"", "\"notify\"")]
#[case::tcp_within_a_stated_time(r#"{"tcp":9100,"within":"30s"}"#, r#"{"tcp":9100,"within":"30s"}"#)]
#[case::http_within_its_default_minute(r#"{"http":":8765/health"}"#, r#"{"http":":8765/health","within":"1m"}"#)]
#[case::exec_within_a_microsecond_past_a_second(r#"{"exec":["test","-e","/run/a b"],"within":"1s 1us"}"#, r#"{"exec":["test","-e","/run/a b"],"within":"1s 1µs"}"#)]
fn readiness_wire_preserves_its_kind_endpoint_and_deadline(#[case] stated: &str, #[case] want: &str) -> Result<(), Failure> {
    let ready = stated.parse::<Ready>()?;
    assert_eq!(serde_json::to_value(&ready)?, zirbana::decoding::read::<serde_json::Value>(want.as_bytes())?, "ready {stated}");
    Ok(())
}
