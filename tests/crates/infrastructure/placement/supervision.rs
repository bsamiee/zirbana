use core::{iter, num::NonZero};

use http::uri::PathAndQuery;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana::app::process::{Http, Lifecycle, Probe, Ready};
use zirbana::{daemon::Supervision, errors::Refusal};
use zirbana_placement::PlanError;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::{Resources, runs};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::{assert_refused, checked, decode};
use zirbana_service_manager::supervision::{Manager, Restart, Scope, Start, Stop};

use crate::{Failure, production, realized};

// --- [VALUES] --------------------------------------------------------------------------

const NODE: &str = r#"{"node":{"path":"shop"}}"#;

const FILES: &str = r#"{"files":{"folder":"shop"}}"#;

// --- [FIXTURES] ------------------------------------------------------------------------

fn program(name: &str, source: &str, processes: &str) -> String { format!(r#"{{"id":"app:{name}","source":{source},"processes":{processes}}}"#) }

fn local_resources(declared: &str, manager: Manager) -> Result<Result<Resources, NEVec<Refusal>>, Failure> {
    let document = checked(&format!(r#"{{"schema":"<version>","backend":"studio",{declared}}}"#))?;
    Ok(document.and_then(|document| Intent::local(&document, manager, &NativeNames::default())).map(|intent| intent.resources))
}

fn lifecycle(probe: Option<Probe<NonZero<u16>>>) -> Lifecycle<NonZero<u16>> { Lifecycle { ready: probe.map(|probe| Ready { probe, .. }), ..Lifecycle::default() } }

const fn health(port: NonZero<u16>) -> Probe<NonZero<u16>> { Probe::Http(Http { port, path: PathAndQuery::from_static("/health") }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::what_a_users_daemon_can_state(r#","limits":{"files":4096},"keep":{"start":"manual","stop":{"signal":"TERM"}}"#, &[], &[])]
#[case::what_a_daemon_of_the_system_can_state(r#","scope":"system","user":"backup","keep":{"ready":{"http":":9100/metrics"}}"#, &[], &[])]
#[case::what_systemd_alone_enforces(
    r#","scope":"system","limits":{"memory":"1GiB","cpus":2,"files":4096},"keep":{"attempts":3,"ready":"notify","stop":{"signal":"HUP"}}"#,
    &["`daemon:sync` keep.attempts", "`daemon:sync` keep.ready", "`daemon:sync` keep.stop.signal", "`daemon:sync` limits.memory", "`daemon:sync` limits.cpus", "`daemon:sync` limits.files"],
    &[]
)]
#[case::a_reload_by_notification(r#","scope":"system","keep":{"ready":"notify","reload":"notify"}"#, &["`daemon:sync` keep.ready", "`daemon:sync` keep.reload"], &[])]
#[case::a_reload_by_signal(r#","files":{"~/.sync":{"content":"x","change":"reload"}},"keep":{"reload":{"signal":"USR1"}}"#, &[], &[])]
#[case::a_watchdog(r#","keep":{"live":{"notify":"30s"}}"#, &["`daemon:sync` keep.live"], &[])]
#[case::log_files(r#","logs":{"maxFiles":1}"#, &[], &["`daemon:sync` logs"])]
#[case::order_within_a_scope(r#","after":["daemon:net"]"#, &["`daemon:sync` after"], &[])]
fn supervisors_report_unsupported_daemon_settings(#[case] fields: &str, #[case] launchd: &[&str], #[case] systemd: &[&str]) -> Result<(), Failure> {
    let declared = format!(r#""local":{{"daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}},{{"id":"daemon:net","command":["net"]}}]}}"#);
    for (manager, want) in [(Manager::Launchd, launchd), (Manager::Systemd, systemd)] {
        assert_refused(local_resources(&declared, manager)?, want, &format!("{fields} under {manager}"));
    }
    Ok(())
}

#[rstest]
#[case::unstated("", [(Scope::User, Start::Login), (Scope::System, Start::Boot)])]
#[case::stated_system(r#","scope":"system""#, [(Scope::System, Start::Boot); 2])]
fn daemon_scope_and_start_depend_on_deployment_target(#[case] fields: &str, #[case] want: [(Scope, Start); 2]) -> Result<(), Failure> {
    let daemons = format!(r#""daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}}]"#);
    let here = local_resources(&format!(r#""local":{{{daemons}}}"#), Manager::Systemd)?.map_err(PlanError::Refused)?.daemons;
    let there = realized(&production(&[], &format!(",{daemons}")))?.resources.daemons;
    let got = iter::chain(here.into_iter().map(|daemon| (daemon.scope, daemon.keep)), there.into_iter().map(|daemon| (daemon.scope, daemon.keep)));
    assert_eq!(got.collect::<Vec<_>>(), want.map(|(scope, start)| (scope, Supervision { start, restart: Restart::OnFailure, stop: Stop::default(), .. })), "{fields}");
    Ok(())
}

#[rstest]
#[case::unstated("", [None, None])]
#[case::on_the_port_it_states(r#","port":8743,"keep":{"ready":{"http":"/health"}}"#, [NonZero::new(8743), None])]
#[case::on_the_port_of_its_probe(r#","lifetime":{"expiring":{"time":"2d"}},"port":8743,"keep":{"ready":{"http":":8744/health"}}"#, [NonZero::new(8744), None])]
#[case::beside_a_check_that_it_lives(r#","port":8743,"keep":{"ready":{"http":":8744/health"},"live":{"http":"/health"}}"#, [NonZero::new(8744), NonZero::new(8743)])]
fn probes_default_to_the_port_of_their_container(#[case] fields: &str, #[case] ports: [Option<NonZero<u16>>; 2]) -> Result<(), Failure> {
    let containers = realized(&production(&[], &format!(r#","containers":[{{"id":"container:search","image":"busybox:1.37.0"{fields}}}]"#)))?.resources.containers;
    let probes = containers.into_iter().map(|container| [container.keep.ready.map(|ready| ready.probe), container.keep.live.map(|live| live.probe)]);
    assert_eq!(probes.collect::<Vec<_>>(), [ports.map(|port| port.map(health))], "{fields}");
    Ok(())
}

#[rstest]
#[case::task(NODE, r#"{"migrate":{"run":"release"}}"#, None, None)]
#[case::continuous(NODE, r#"{"web":{"port":3000,"keep":{"ready":{"http":"/health"}}}}"#, NonZero::new(3000), NonZero::new(3000).map(health))]
#[case::file_server(FILES, "{}", None, None)]
fn process_port_controls_publication_and_readiness(
    #[case] source: &str,
    #[case] processes: &str,
    #[case] published: Option<NonZero<u16>>,
    #[case] want: Option<Probe<NonZero<u16>>>,
) -> Result<(), Failure> {
    let runs = realized(&production(&[program("shop", source, processes)], ""))?.processes;
    assert_eq!(runs.into_iter().map(|run| (run.published, run.keep)).collect::<Vec<_>>(), [(published, lifecycle(want))], "{source} {processes}");
    Ok(())
}

#[rstest]
#[case::stated(NODE, r#"{"web":{"entry":["node","serve.js"]}}"#, Ok(Some(nev!["node".to_owned(), "serve.js".to_owned()])))]
#[case::default_of_its_source(NODE, "{}", Ok(Some(nev!["npm".to_owned(), "start".to_owned()])))]
#[case::executable_of_a_project_file(r#"{"dotnet":{"path":"shop/Acme.Shop.csproj"}}"#, "{}", Ok(Some(nev!["./Acme.Shop".to_owned()])))]
#[case::custom_build_that_installs_no_binary(r#"{"rust":{"path":"shop","bin":"shop","build":["just","build"]}}"#, "{}", Err("`app:shop/process:web`".to_owned()))]
#[case::left_to_the_file_server(FILES, "{}", Ok(None))]
#[case::source_without_a_default(r#"{"python":{"path":"shop"}}"#, "{}", Err("`app:shop/process:web`".to_owned()))]
fn process_entry_overrides_source_command(#[case] source: &str, #[case] processes: &str, #[case] want: Result<Option<NEVec<String>>, String>) -> Result<(), Failure> {
    let document = decode(&production(&[program("shop", source, processes)], ""))?;
    let app = document.apps.first().ok_or(Failure::Missing("app"))?;
    let command = runs([app]).next().ok_or(Failure::Missing("process"))?.command(&app.source);
    let got = command.map_err(|error| if let PlanError::Unconnected { subject, .. } = error { subject.to_string() } else { error.to_string() });
    assert_eq!(got, want, "{source} {processes}");
    Ok(())
}
