use core::num::NonZero;

use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_document::definition::Document;
use zirbana_document::definition::DocumentError;
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::host::{Os, Scope, Supervisor};
use zirbana_document::identity::{Id, Kind};
use zirbana_document::measure::Duration;
use zirbana_document::names::Name;
use zirbana_document::process::{Attempts, Keep, Ready, Restart, Start, Stop};
use zirbana_plan::placement::{Candidates, Placement, placed};
use zirbana_plan::resources::{Resources, resolved};

use crate::document::{decode, thing};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error(transparent)]
    Refused(#[from] Refusal),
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

// --- [FIXTURES]

fn search(fields: &str) -> Result<Document, DocumentError> {
    decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"containers":[{{"id":"container:search","image":"busybox:1.37.0"{fields}}}]}}}}"#))
}

fn sync(fields: &str) -> Result<Document, DocumentError> {
    decode(&format!(r#"{{"schema":"<version>","backend":"tools","local":{{"daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}},{{"id":"daemon:net","command":["net"]}}]}}}}"#))
}

fn machine(fields: &str) -> Result<Document, DocumentError> {
    decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","forms":["cloudflare.r2","doppler.project"],"environments":[{{"id":"environment:production",
        "machines":[{{"id":"machine:web","capacity":{{"ssh":{{"host":"203.0.113.7"}}}}}}]{fields}}}]}}"#
    ))
}

fn placed_alone(document: &Document) -> Result<Result<Placement<Candidates, Candidates>, NEVec<Refusal>>, Failure> {
    match &document.environments {
        [environment] => Ok(placed(document, environment)),
        _ => Err(Failure::Environments),
    }
}

fn refusals<T>(outcome: Result<T, NEVec<Refusal>>) -> Result<(), NEVec<Refusal>> {
    outcome.map(|_| ()).map_err(|mut refused| {
        refused.sort_by_key(|refusal| format!("{refusal:?}"));
        refused
    })
}

fn failing(want: Vec<Refusal>) -> Result<(), NEVec<Refusal>> { NEVec::try_from_vec(want).map_or(Ok(()), Err) }

fn unhonored(kind: Kind, name: &str, fields: &[Field], supervisor: Supervisor, within: &Subject) -> Result<Vec<Refusal>, Refusal> {
    let subject = Box::new(thing(kind, name)?);
    let mut want =
        fields.iter().map(|field| Refusal::Unhonored { subject: subject.clone(), field: field.clone(), by: By::Supervisor(supervisor), within: Box::new(within.clone()) }).collect::<Vec<_>>();
    want.sort_by_cached_key(|refusal| format!("{refusal:?}"));
    Ok(want)
}

const fn kept(start: Start, restart: Restart) -> Keep<Start, Restart, NonZero<u16>> {
    Keep { start, restart, attempts: Attempts::Unlimited, ready: None, stop: Stop { signal: None, within: Duration::from_secs(const { NonZero::new(10).unwrap() }) } }
}

// --- [CONTAINERS]

#[rstest]
#[case::login(r#","keep":{"start":"login"}"#, &[Field::Start])]
#[case::never_beside_the_default_boot(r#","keep":{"restart":"never"}"#, &[Field::Start])]
#[case::count_beside_the_default_always(r#","keep":{"attempts":3}"#, &[Field::Attempts])]
#[case::notify(r#","keep":{"ready":"notify"}"#, &[Field::Ready])]
#[case::request_naming_no_port_of_a_container_stating_none(r#","keep":{"ready":{"http":"/health"}}"#, &[Field::Ready])]
#[case::independent_fields(r#","keep":{"start":"login","attempts":3,"ready":"notify"}"#, &[Field::Start, Field::Attempts, Field::Ready])]
fn docker_refuses_of_a_container_on_either_host_what_it_cannot_honor(#[case] fields: &str, #[case] faults: &[Field], #[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let want = unhonored(Kind::Container, "search", faults, Supervisor::Docker, &Subject::Local)?;
    assert_eq!(refusals(resolved(&search(fields)?, system)), failing(want), "container fields {fields} on {system:?}");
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
    let Resources { containers, daemons: _, instances: _ } = resolved(&search(fields)?, Os::Linux).map_err(Failure::Resolved)?;
    let expected = json!({"start":start,"restart":restart,"attempts":attempts.map_or_else(|| json!("unlimited"), |count| json!(count)),"ready":ready,"stop":{"signal":signal,"within":"10s"}});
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
    let Resources { containers: _, daemons, instances: _ } = resolved(&sync(fields)?, Os::Linux).map_err(Failure::Resolved)?;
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
#[case::boot_under_the_default_user_scope(r#","keep":{"start":"boot"}"#, &[Field::Start], &[Field::Start])]
#[case::login_under_system_scope(r#","scope":"system","keep":{"start":"login"}"#, &[Field::Start], &[Field::Start])]
#[case::user_under_user_scope(r#","user":"backup""#, &[Field::User], &[Field::User])]
#[case::user_under_system_scope(r#","scope":"system","user":"backup""#, &[], &[])]
#[case::request_naming_no_port(r#","keep":{"ready":{"http":"/metrics"}}"#, &[Field::Ready], &[Field::Ready])]
#[case::request_naming_a_port(r#","keep":{"ready":{"http":":9100/metrics"}}"#, &[], &[])]
#[case::notify(r#","keep":{"ready":"notify"}"#, &[Field::Ready], &[])]
#[case::count(r#","keep":{"attempts":3}"#, &[Field::Attempts], &[])]
#[case::signal_other_than_term(r#","keep":{"stop":{"signal":"INT"}}"#, &[Field::Signal], &[])]
#[case::term(r#","keep":{"stop":{"signal":"TERM"}}"#, &[], &[])]
#[case::command_probe_within_under_a_millisecond(r#","keep":{"ready":{"exec":["sync","--check"],"within":"999us"}}"#, &[], &[])]
#[case::memory(r#","limits":{"memory":"1GiB"}"#, &[Field::Memory], &[])]
#[case::processors(r#","limits":{"cpus":2}"#, &[Field::Cpus], &[])]
#[case::open_files_under_system_scope(r#","scope":"system","limits":{"files":4096}"#, &[Field::Files], &[])]
#[case::open_files_under_user_scope(r#","limits":{"files":4096}"#, &[], &[])]
#[case::after(r#","after":["daemon:net"]"#, &[Field::After], &[])]
#[case::dependency_from_a_different_scope(r#","scope":"system","after":["daemon:net"]"#, &[Field::After], &[Field::After])]
#[case::log_files(r#","logs":{"maxFiles":1}"#, &[], &[Field::Logs])]
#[case::every_field_launchd_refuses_at_once(
    r#","scope":"system","limits":{"memory":"1GiB","cpus":2,"files":4096},"keep":{"attempts":3,"ready":"notify","stop":{"signal":"HUP"}}"#,
    &[Field::Attempts, Field::Ready, Field::Signal, Field::Memory, Field::Cpus, Field::Files],
    &[]
)]
fn each_supervisor_refuses_of_a_daemon_what_it_cannot_honor(#[case] fields: &str, #[case] launchd: &[Field], #[case] systemd: &[Field]) -> Result<(), Failure> {
    let document = sync(fields)?;
    let want = [failing(unhonored(Kind::Daemon, "sync", launchd, Supervisor::Launchd, &Subject::Local)?), failing(unhonored(Kind::Daemon, "sync", systemd, Supervisor::Systemd, &Subject::Local)?)];
    assert_eq!([Os::Macos, Os::Linux].map(|system| refusals(resolved(&document, system))), want, "daemon fields {fields} under launchd, then systemd");
    Ok(())
}

#[test]
fn machine_refuses_a_container_by_docker_and_a_daemon_by_systemd() -> Result<(), Failure> {
    let things = concat!(
        r#","containers":[{"id":"container:search","image":"busybox:1.37.0","keep":{"start":"login"}}],"#,
        r#""daemons":[{"id":"daemon:sync","command":["sync"],"limits":{"memory":"1GiB"},"keep":{"start":"login"}}]"#
    );
    let production = thing(Kind::Environment, "production")?;
    let mut want =
        [unhonored(Kind::Container, "search", &[Field::Start], Supervisor::Docker, &production)?, unhonored(Kind::Daemon, "sync", &[Field::Start], Supervisor::Systemd, &production)?].concat();
    want.sort_by_cached_key(|refusal| format!("{refusal:?}"));
    assert_eq!(refusals(placed_alone(&machine(things)?)?), failing(want), "a container starting at login and a system daemon at login, its memory limit honored");
    Ok(())
}

#[rstest]
#[case::notify("\"notify\"", "\"notify\"")]
#[case::tcp_within_a_stated_time(r#"{"tcp":9100,"within":"30s"}"#, r#"{"tcp":9100,"within":"30s"}"#)]
#[case::http_within_its_default_minute(r#"{"http":":8765/health"}"#, r#"{"http":":8765/health","within":"1m"}"#)]
#[case::exec_within_a_microsecond_past_a_second(r#"{"exec":["test","-e","/run/a b"],"within":"1s 1us"}"#, r#"{"exec":["test","-e","/run/a b"],"within":"1s 1µs"}"#)]
fn readiness_wire_preserves_its_kind_endpoint_and_deadline(#[case] stated: &str, #[case] want: &str) -> Result<(), Failure> {
    let ready = stated.parse::<Ready>()?;
    assert_eq!(serde_json::to_value(&ready)?, zirbana_document::wire::read::<serde_json::Value>(want.as_bytes())?, "ready {stated}");
    Ok(())
}
