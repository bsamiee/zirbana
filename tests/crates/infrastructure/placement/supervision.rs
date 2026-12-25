use core::iter;
use core::num::NonZero;

use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use http::uri::PathAndQuery;
use zirbana::app::process::{Http, Probe, Ready, Restart, Start, Supervision};
use zirbana::daemon::Scope;
use zirbana::errors::Refusal;
use zirbana_placement::PlanError;
use zirbana_placement::resources::{Os, Resources, Run, resolved};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::{assert_refused, checked, decode};

use crate::{Failure, production, realized};

// --- [VALUES] --------------------------------------------------------------------------

const NODE: &str = r#"{"node":{"path":"shop"}}"#;

const FILES: &str = r#"{"files":{"folder":"shop"}}"#;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn program(name: &str, source: &str, processes: &str) -> String { format!(r#"{{"id":"app:{name}","source":{source},"processes":{processes}}}"#) }

fn computer(stated: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, Failure> {
    let document = checked(&format!(r#"{{"schema":"<version>","backend":"studio",{stated}}}"#))?;
    Ok(document.and_then(|document| resolved(&document, system, &NativeNames::default())))
}

fn kept(start: Start, restart: Restart, probe: Option<Probe<NonZero<u16>>>) -> Supervision<Start, Restart, NonZero<u16>> {
    Supervision { start, restart, ready: probe.map(|probe| Ready::Probe { probe, within: Ready::within() }), .. }
}

const fn health(port: NonZero<u16>) -> Probe<NonZero<u16>> { Probe::Http(Http { port, path: PathAndQuery::from_static("/health") }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::boot_and_a_user_in_user_scope(r#","user":"backup","keep":{"start":"boot"}"#, &["`daemon:sync` keep.start", "`daemon:sync` user"], &["`daemon:sync` keep.start", "`daemon:sync` user"])]
#[case::what_a_users_daemon_can_state(r#","limits":{"files":4096},"keep":{"start":"manual","stop":{"signal":"TERM"}}"#, &[], &[])]
#[case::login_for_the_system(r#","scope":"system","keep":{"start":"login"}"#, &["`daemon:sync` keep.start"], &["`daemon:sync` keep.start"])]
#[case::what_a_daemon_of_the_system_can_state(r#","scope":"system","user":"backup","keep":{"ready":{"http":":9100/metrics"}}"#, &[], &[])]
#[case::a_request_to_no_port(r#","keep":{"ready":{"http":"/metrics"}}"#, &["`daemon:sync` keep.ready"], &["`daemon:sync` keep.ready"])]
#[case::what_systemd_alone_enforces(
    r#","scope":"system","limits":{"memory":"1GiB","cpus":2,"files":4096},"keep":{"attempts":3,"ready":"notify","stop":{"signal":"HUP"}}"#,
    &["`daemon:sync` keep.attempts", "`daemon:sync` keep.ready", "`daemon:sync` keep.stop.signal", "`daemon:sync` limits.memory", "`daemon:sync` limits.cpus", "`daemon:sync` limits.files"],
    &[]
)]
#[case::log_files(r#","logs":{"maxFiles":1}"#, &[], &["`daemon:sync` logs"])]
#[case::order_within_a_scope(r#","after":["daemon:net"]"#, &["`daemon:sync` after"], &[])]
#[case::order_across_scopes(r#","scope":"system","after":["daemon:net"]"#, &["`daemon:sync` after"], &["`daemon:sync` after"])]
fn a_supervisor_refuses_what_it_cannot_keep(#[case] fields: &str, #[case] launchd: &[&str], #[case] systemd: &[&str]) -> Result<(), Failure> {
    let stated = format!(r#""local":{{"daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}},{{"id":"daemon:net","command":["net"]}}]}}"#);
    for (system, want) in [(Os::Macos, launchd), (Os::Linux, systemd)] {
        assert_refused(computer(&stated, system)?, want, &format!("{fields} on {system:?}"));
    }
    Ok(())
}

#[rstest]
#[case::unstated("", [(Scope::User, Start::Login), (Scope::System, Start::Boot)])]
#[case::stated_user(r#","scope":"user""#, [(Scope::User, Start::Login); 2])]
#[case::stated_system(r#","scope":"system""#, [(Scope::System, Start::Boot); 2])]
fn a_daemon_is_its_users_on_this_computer_and_the_systems_on_a_machine(#[case] fields: &str, #[case] want: [(Scope, Start); 2]) -> Result<(), Failure> {
    let daemons = format!(r#""daemons":[{{"id":"daemon:sync","command":["sync"]{fields}}}]"#);
    let here = computer(&format!(r#""local":{{{daemons}}}"#), Os::Linux)?.map_err(PlanError::Refused)?.daemons;
    let there = realized(&production(&[], &format!(",{daemons}")))?.resources.daemons;
    let got = iter::chain(here.into_iter().map(|daemon| (daemon.scope, daemon.keep)), there.into_iter().map(|daemon| (daemon.scope, daemon.keep)));
    assert_eq!(got.collect::<Vec<_>>(), want.map(|(scope, start)| (scope, kept(start, Restart::OnFailure, None))), "{fields}");
    Ok(())
}

#[rstest]
#[case::stable("", kept(Start::Boot, Restart::Always, None))]
#[case::ephemeral(r#","lifetime":"ephemeral""#, kept(Start::Manual, Restart::Never, None))]
#[case::stated_policy(r#","port":8743,"keep":{"start":"manual","restart":"on-failure","ready":{"http":"/health"}}"#, kept(Start::Manual, Restart::OnFailure, NonZero::new(8743).map(health)))]
#[case::expiring_and_a_stated_probe_port(
    r#","lifetime":{"expiring":{"time":"2d"}},"port":8743,"keep":{"ready":{"http":":8744/health"}}"#,
    kept(Start::Boot, Restart::Always, NonZero::new(8744).map(health))
)]
fn a_container_is_kept_by_its_lifetime_and_port_where_it_states_nothing(#[case] fields: &str, #[case] want: Supervision<Start, Restart, NonZero<u16>>) -> Result<(), Failure> {
    let containers = realized(&production(&[], &format!(r#","containers":[{{"id":"container:search","image":"busybox:1.37.0"{fields}}}]"#)))?.resources.containers;
    assert_eq!(containers.into_iter().map(|container| container.keep).collect::<Vec<_>>(), [want], "{fields}");
    Ok(())
}

#[rstest]
#[case::task(NODE, r#"{"migrate":{"run":"release"}}"#, None, kept(Start::Manual, Restart::Never, None))]
#[case::continuous(NODE, r#"{"web":{"port":3000,"keep":{"ready":{"http":"/health"}}}}"#, NonZero::new(3000), kept(Start::Boot, Restart::Always, NonZero::new(3000).map(health)))]
#[case::file_server(FILES, "{}", None, kept(Start::Boot, Restart::Always, NonZero::new(8787).map(Probe::Tcp)))]
#[case::file_server_at_a_stated_port(FILES, r#"{"web":{"port":9000}}"#, NonZero::new(9000), kept(Start::Boot, Restart::Always, NonZero::new(9000).map(Probe::Tcp)))]
fn a_process_publishes_the_port_it_states_and_restarts_unless_it_is_a_task(
    #[case] source: &str,
    #[case] processes: &str,
    #[case] published: Option<NonZero<u16>>,
    #[case] want: Supervision<Start, Restart, NonZero<u16>>,
) -> Result<(), Failure> {
    let runs = realized(&production(&[program("shop", source, processes)], ""))?.processes;
    assert_eq!(runs.into_iter().map(|run| (run.published, run.keep)).collect::<Vec<_>>(), [(published, want)], "{source} {processes}");
    Ok(())
}

#[rstest]
#[case::within_an_app("{}", r#"{"api":{"port":3000},"web":{"port":3000}}"#, &["`app:shop/process:web` port <- `app:shop/process:api` port"])]
#[case::across_apps(r#"{"web":{"port":3000}}"#, r#"{"web":{"port":3000}}"#, &["`app:shop/process:web` port <- `app:desk/process:web` port"])]
#[case::stated_by_none("{}", "{}", &[])]
fn a_port_of_this_computer_belongs_to_one_process(#[case] desk: &str, #[case] shop: &str, #[case] want: &[&str]) -> Result<(), Failure> {
    let apps = [program("desk", FILES, desk), program("shop", FILES, shop)].join(",");
    assert_refused(computer(&format!(r#""apps":[{apps}]"#), Os::Linux)?, want, &apps);
    Ok(())
}

#[rstest]
#[case::stated(NODE, r#"{"web":{"entry":["node","serve.js"]}}"#, Ok(Some(nev!["node".to_owned(), "serve.js".to_owned()])))]
#[case::default_of_its_source(NODE, "{}", Ok(Some(nev!["npm".to_owned(), "start".to_owned()])))]
#[case::executable_of_a_project_file(r#"{"dotnet":{"path":"shop/Acme.Shop.csproj"}}"#, "{}", Ok(Some(nev!["./Acme.Shop".to_owned()])))]
#[case::custom_build_that_installs_no_binary(r#"{"rust":{"path":"shop","bin":"shop","build":["just","build"]}}"#, "{}", Err("`app:shop/process:web`".to_owned()))]
#[case::left_to_the_file_server(FILES, "{}", Ok(None))]
#[case::source_without_a_default(r#"{"python":{"path":"shop"}}"#, "{}", Err("`app:shop/process:web`".to_owned()))]
fn a_process_runs_its_entry_or_the_default_of_its_source(#[case] source: &str, #[case] processes: &str, #[case] want: Result<Option<NEVec<String>>, String>) -> Result<(), Failure> {
    let document = decode(&production(&[program("shop", source, processes)], ""))?;
    let app = document.apps.first().ok_or(Failure::Missing("app"))?;
    let (name, process) = app.processes().next().ok_or(Failure::Missing("process"))?;
    let command = Run::local(app, name, process)?.command(&app.source);
    let got = command.map_err(|error| if let PlanError::Unconnected { subject, .. } = error { subject.to_string() } else { error.to_string() });
    assert_eq!(got, want, "{source} {processes}");
    Ok(())
}
