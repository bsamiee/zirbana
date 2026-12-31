use core::{iter, num::NonZero};

use http::uri::PathAndQuery;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana::app::process::{Http, Probe};
use zirbana::{daemon, errors::Refusal};
use zirbana_declarations::{App, Container, Daemon, Lifecycle, Limits, Live, Liveness, Logs, OnChange, Process, ProgramFile, Readiness, Ready, Reload, Scope, ServiceReload, Signal};
use zirbana_declarations::{Start, Stop, Supervision, app, backend, container, daemon, dotnet, expiring, files, local, node, python, rust};
use zirbana_placement::PlanError;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::{Resources, runs};
use zirbana_placement::services::NativeNames;
use zirbana_project_tests::{assert_refused, document};
use zirbana_service_manager::supervision::{self, Manager};

use crate::{Failure, Fleet, production, studio};

// --- [FIXTURES] ------------------------------------------------------------------------

fn sync(keep: Supervision) -> Daemon { daemon("sync", "sync").keep(keep) }

fn search() -> Container { container("search", "busybox:1.37.0").port(8_743) }

fn on_this_computer(daemons: impl IntoIterator<Item = Daemon>, manager: Manager) -> Result<Result<Resources, NEVec<Refusal>>, Failure> {
    let document = document(&backend("studio").local(local().daemons(daemons)))?;
    Ok(Intent::local(&document, manager, &NativeNames::default()).map(|intent| intent.resources))
}

fn health(port: u16) -> Option<Probe<NonZero<u16>>> { NonZero::new(port).map(|port| Probe::Http(Http { port, path: PathAndQuery::from_static("/health") })) }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::what_a_daemon_of_a_user_can_state(sync(Supervision::new().start(Start::Manual).stop(Stop::new().signal(Signal::Term))).limits(Limits::new().files(4_096)), &[], &[])]
#[case::what_a_daemon_of_the_system_can_state(sync(Supervision::new().ready(Ready::from(Ready::http(":9100/metrics")))).scope(Scope::System).user("backup"), &[], &[])]
#[case::what_systemd_alone_enforces(
    sync(Supervision::new().attempts(3).ready(Readiness::notify()).stop(Stop::new().signal(Signal::Hup))).scope(Scope::System).limits(Limits::new().memory("1GiB").cpus(2).files(4_096)),
    &["`daemon:sync` keep.attempts", "`daemon:sync` keep.ready", "`daemon:sync` keep.stop.signal", "`daemon:sync` limits.memory", "`daemon:sync` limits.cpus", "`daemon:sync` limits.files"],
    &[]
)]
#[case::a_reload_by_notification(
    sync(Supervision::new().ready(Readiness::notify()).reload(ServiceReload::notify())).scope(Scope::System), &["`daemon:sync` keep.ready", "`daemon:sync` keep.reload"], &[]
)]
#[case::a_reload_by_signal(sync(Supervision::new().reload(Reload::signal(Signal::Usr1))).files("~/.sync", ProgramFile::new("x").change(OnChange::Reload)), &[], &[])]
#[case::a_watchdog(sync(Supervision::new().live(Liveness::notify("30s"))), &["`daemon:sync` keep.live"], &[])]
#[case::log_files(daemon("sync", "sync").logs(Logs::new().max_files(1)), &[], &["`daemon:sync` logs"])]
#[case::order_within_a_scope(daemon("sync", "sync").after(daemon("net", "net")), &["`daemon:sync` after"], &[])]
fn a_service_manager_refuses_what_it_does_not_enforce(#[case] declared: Daemon, #[case] launchd: &[&str], #[case] systemd: &[&str]) -> Result<(), Failure> {
    for (manager, want) in [(Manager::Launchd, launchd), (Manager::Systemd, systemd)] {
        assert_refused(on_this_computer([declared.clone(), daemon("net", "net")], manager)?, want, &manager.to_string());
    }
    Ok(())
}

#[rstest]
#[case::it_leaves_open(None, [(supervision::Scope::User, supervision::Start::Login), (supervision::Scope::System, supervision::Start::Boot)])]
#[case::it_states(Some(Scope::System), [(supervision::Scope::System, supervision::Start::Boot); 2])]
fn a_daemon_starts_here_and_there_in_the_scope(#[case] scope: Option<Scope>, #[case] want: [(supervision::Scope, supervision::Start); 2]) -> Result<(), Failure> {
    let declared = scope.into_iter().fold(daemon("sync", "sync"), Daemon::scope);
    let here = on_this_computer([declared.clone()], Manager::Systemd)?.map_err(PlanError::Refused)?.daemons;
    let there = Fleet::new(&studio(production(["web"]).daemons(declared)))?.placed()?.intent.resources.daemons;
    let got = iter::chain(here.into_iter().map(|daemon| (daemon.scope, daemon.keep)), there.into_iter().map(|daemon| (daemon.scope, daemon.keep)));
    let want = want.map(|(scope, start)| (scope, daemon::Supervision { start, restart: supervision::Restart::OnFailure, stop: supervision::Stop::default(), .. }));
    assert_eq!(got.collect_vec(), want);
    Ok(())
}

#[rstest]
#[case::its_own(search().keep(Lifecycle::new().ready(Ready::http("/health"))), [health(8_743), None])]
#[case::one_that_the_probe_states(search().lifetime(expiring("2d")).keep(Lifecycle::new().ready(Ready::http(":8744/health"))), [health(8_744), None])]
#[case::one_for_each_question(search().keep(Lifecycle::new().ready(Ready::http(":8744/health")).live(Live::http("/health"))), [health(8_744), health(8_743)])]
fn a_container_is_probed_at_the_port(#[case] declared: Container, #[case] want: [Option<Probe<NonZero<u16>>>; 2]) -> Result<(), Failure> {
    let containers = Fleet::new(&studio(production(["web"]).containers(declared)))?.placed()?.intent.resources.containers;
    let probes = containers.into_iter().map(|container| [container.keep.ready.map(|ready| ready.probe), container.keep.live.map(|live| live.probe)]);
    assert_eq!(probes.collect_vec(), [want]);
    Ok(())
}

#[rstest]
#[case::it_states(app("shop", node("shop")).processes("web", Process::new().entry(["node", "serve.js"])), Ok(Some(nev!["node".to_owned(), "serve.js".to_owned()])))]
#[case::of_its_source(app("shop", node("shop")), Ok(Some(nev!["npm".to_owned(), "start".to_owned()])))]
#[case::of_its_project_file(app("shop", dotnet("shop/Acme.Shop.csproj")), Ok(Some(nev!["./Acme.Shop".to_owned()])))]
#[case::that_a_custom_build_leaves_open(app("shop", rust("shop").bin("shop").build(["just", "build"])), Err("`app:shop/process:web`"))]
#[case::that_python_leaves_open(app("shop", python("shop")), Err("`app:shop/process:web`"))]
#[case::of_the_file_server(app("shop", files("shop")), Ok(None))]
fn a_process_runs_the_command(#[case] declared: App, #[case] want: Result<Option<NEVec<String>>, &str>) -> Result<(), Failure> {
    let document = document(&backend("studio").apps(declared))?;
    let app = document.apps.first().ok_or(Failure::Missing("app"))?;
    let command = runs([app]).next().ok_or(Failure::Missing("process"))?.command(&app.source);
    let command = command.map_err(|error| if let PlanError::Unconnected { subject, .. } = error { subject.to_string() } else { error.to_string() });
    assert_eq!(command, want.map_err(str::to_owned));
    Ok(())
}
