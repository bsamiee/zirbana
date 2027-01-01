use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use itertools::Itertools;
use rstest::rstest;
use rustix::process::Signal;
use sysexits::ExitCode;
use uuid::Uuid;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Backend, Process, ProcessRun, Ready, Upkeep, Visibility, app, environment, image, route};
use zirbana_deployment::releases::runs::{Action, RunReport, RunState};
use zirbana_deployment::{RunHandle, releases};
use zirbana_docker_tests::{Call, Outage};
use zirbana_faults::{Failpoint, Fault, Pause, SweepError, sweep};

use crate::support::deployment::{APPLY, Deployment, HOST};
use crate::support::fixtures::{eventually, settles, visited_every};
use crate::support::machines::{Machine, awaits_a_task, creates_a_component};
use crate::support::programs::{httpd, kill_on_stop, site, site_container};
use crate::support::{BUSYBOX, Invocation, Report, WITHIN, interrupt_worker, unique, variant};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn visited<T>(web: &Machine, work: impl Future<Output = Outcome<T>>) -> Outcome<(T, BTreeSet<String>)> {
    let pages = RefCell::new(BTreeSet::new());
    let visit = async || {
        let page = web.served(HOST).await?;
        pages.borrow_mut().insert(page);
        Ok(())
    };
    let done = visited_every(Duration::from_millis(50), visit, work).await?;
    Ok((done, pages.take()))
}

async fn until_alone<const COPIES: usize>(web: &Machine, copies: [&str; COPIES]) -> Outcome {
    let running = async || {
        let components = web.components().await?;
        Ok((components.keys().map(|component| component.root().to_string()).sorted().collect::<Vec<_>>(), web.running().await?.len()))
    };
    let expected = copies.into_iter().chain(["ingress"]).map(str::to_owned).collect::<Vec<_>>();
    settles(running, (expected, COPIES + 1), "what runs beside the entrance").await
}

async fn resumed(shop: &Deployment, id: Uuid) -> Outcome<RunReport> {
    shop.run(Action::Resume, id).answer::<RunReport>().await?;
    let report: RunReport = shop.run(Action::Follow, id).answer().await?;
    assert_matches!(&report.status, RunState::Succeeded { .. }, "{report}");
    Ok(report)
}

fn order(report: &RunReport) -> Vec<(u64, u64)> { report.events.iter().map(|event| (event.attempt, event.sequence)).collect() }

// --- [FIXTURES] ------------------------------------------------------------------------

fn page(word: &str) -> App { site("web", word) }
fn migrating(word: &str) -> App { page(word).processes("migrate", Process::new().entry(["sleep", "3"]).run(ProcessRun::release())) }

fn routed(shop: &Deployment, app: &App) -> Backend {
    let [web] = &shop.machines;
    shop.backend().apps(app).environments(shop.serving(app.select("web"), web))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [WORKERS]

#[tokio::test]
async fn a_release_killed_after_any_change_keeps_answering_and_the_next_apply_finishes_it() -> Result<(), SweepError<Box<dyn Error>>> {
    const fn changes_the_release(call: &Call) -> bool {
        !matches!(call, Call::Read { .. } | Call::Create { name: None } | Call::Start { .. } | Call::Exec { .. } | Call::Wait { .. } | Call::Remove { .. } | Call::Other { .. })
    }

    let alone = |shop: &Deployment, word: &str| {
        let ([web], app, boxed) = (&shop.machines, page(word), site_container("box", word));
        let routes = [route(&app), route(&boxed).subdomain("box")].map(|route| route.visibility(Visibility::Private));
        shop.backend().apps(&app).environments(shop.with_entrance(web).containers(&boxed).routes(routes))
    };
    let idle = Mutex::new(Vec::<Deployment>::new());
    sweep(Fault::CrashAfter, 4, async |point: &Arc<Failpoint>| {
        let released = idle.lock().pop();
        let shop = match released {
            Some(shop) => shop,
            None => {
                let shop = Deployment::start("cut").await?;
                shop.deploy(&alone(&shop, &unique("version"))).await?;
                shop
            }
        };
        let ([web], next) = (&shop.machines, unique("version"));
        shop.declare(&alone(&shop, &next))?;
        let releasing = async {
            let docker = web.intercept(point, changes_the_release)?;
            interrupt_worker(point, &mut shop.engine(APPLY), Signal::KILL).await?;
            drop(docker);
            shop.converge().await
        };
        visited(web, releasing).await?;
        assert_eq!([web.served(HOST).await?, web.served(&format!("box.{HOST}")).await?], [next.as_str(); 2], "the app and the container after {point}");
        until_alone(web, ["app:web", "container:box"]).await?;
        idle.lock().push(shop);
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_first_release_killed_after_its_network_its_proxy_and_its_routes_and_a_later_one_cut_by_a_power_loss_leave_a_machine_that_takes_the_next() -> Outcome {
    const UNTIL_NOTICED: Duration = Duration::from_mins(5);
    let shop = Deployment::start("begun").await?;
    let [web] = &shop.machines;
    let killed = async |is_moment: fn(&Call) -> bool| web.kill_worker(&mut shop.engine(APPLY), &Fault::CrashAfter.at(0), is_moment).await;
    let profiled = web.handle().upkeep(Upkeep::new().sysctls("kernel.hostname", web.name()));
    shop.declare(&shop.backend().apps(page("first")).environments(environment("production").machines(profiled)))?;
    killed(Call::is_create_network).await?;
    let profile = web.exec(&["grep", "-rlFx", &format!("kernel.hostname = {}", web.name()), "/etc/sysctl.d"])?;
    shop.declare(&routed(&shop, &page("first")))?;
    killed(creates_a_component).await?;
    killed(Call::is_upload).await?;
    shop.converge().await?;
    web.exec(&["test", "!", "-e", &profile]).map_err(|error| format!("a kernel profile that left the definition stays: {error}"))?;
    assert_eq!(web.served(HOST).await?, "first");
    until_alone(web, ["app:web"; 2]).await?;

    shop.declare(&routed(&shop, &page("second")))?;
    let held = web.hold(&mut shop.engine(APPLY), Pause::after(0), Call::is_upload).await?;
    let outage = web.interrupt(Outage::PowerLoss).await?;
    let cut = Report::read(&held.ended(UNTIL_NOTICED).await?)?;
    assert!(!cut.failures().is_empty(), "the machine went dark and nothing failed: {cut:?}");
    outage.end().await?;
    eventually(async || Ok(web.served(HOST).await?)).await.map_err(|error| format!("no version of the app answers after the start: {error}"))?;
    shop.deploy(&routed(&shop, &page("third"))).await?;
    assert_eq!(web.served(HOST).await?, "third");
    until_alone(web, ["app:web"; 2]).await
}

#[tokio::test]
async fn visitors_are_served_beside_a_version_that_ends_one_that_is_interrupted_cancelled_and_resumed_and_one_that_replaces_a_killed_switch() -> Outcome {
    let shop = Deployment::start("stopped").await?;
    let [web] = &shop.machines;
    shop.deploy(&routed(&shop, &page("first"))).await?;
    let former = (BTreeSet::from(["first".to_owned()]), web.running().await?);

    let ending = Process::new().entry(["sh", "-c", r"printf 'the %s is unset\n' greeting; exit 78"]).port(8080).keep(kill_on_stop().ready(Ready::tcp(8080)));
    shop.declare(&routed(&shop, &app("web", image(BUSYBOX)).processes("web", ending)))?;
    let (refused, pages) = visited(web, shop.apply()).await?;
    assert!(refused.failures().iter().any(|failure| failure.contains("the greeting is unset")), "nobody learns what the version printed: {refused:?}");
    assert_eq!((pages, web.running().await?), former, "{refused:?}");

    shop.declare(&routed(&shop, &page("second")))?;
    let held = web.hold(&mut shop.engine(APPLY), Pause::before(1), Call::is_start).await?;
    held.command.signal_worker(Signal::INT)?;
    let (stopped, pages) = visited(web, held.ended(WITHIN)).await?;
    assert!(!stopped.status.success(), "an interrupted run reports a release: {stopped:?}");
    assert_eq!((pages, web.running().await?), former, "a release that never switched its routes: {stopped:?}");

    let RunHandle { id, .. } = variant(&stopped.stdout).map_err(|error| format!("{error}: {stopped:?}"))?;
    let cancelled: RunReport = shop.run(Action::Cancel, id).answer().await?;
    assert_matches!(cancelled.status, RunState::Cancelled { .. }, "{cancelled}");
    let cut = cancelled.end.ok_or_else(|| format!("nobody learns where the events of a cancelled run end: {cancelled}"))?;
    let report = resumed(&shop, id).await?;
    assert_eq!(order(&report), (1..=report.cursor).map(|sequence| (1 + u64::from(sequence > cut), sequence)).collect::<Vec<_>>(), "the second attempt goes on behind the {cut} events of the first");
    assert_eq!(web.served(HOST).await?, "second");

    shop.declare(&routed(&shop, &page("third")))?;
    web.kill_worker(&mut shop.engine(APPLY), &Fault::CrashAfter.at(0), Call::is_upload).await?;
    visited(web, shop.deploy(&routed(&shop, &page("fourth")))).await?;
    assert_eq!(web.served(HOST).await?, "fourth");
    until_alone(web, ["app:web"; 2]).await
}

// --- [CLIENTS]

#[tokio::test]
async fn a_release_goes_on_when_its_terminal_is_gone_and_tells_each_reader_what_they_missed() -> Outcome {
    let (shop, pause) = (Deployment::start("terminal").await?, Pause::before(0));
    let [web] = &shop.machines;
    shop.declare(&routed(&shop, &migrating("submitted")))?;
    let _docker = web.intercept(&pause.point, awaits_a_task)?;
    let mut terminal = shop.engine(APPLY).start()?;
    let id = terminal.submitted().await?;
    let paused = terminal.paused(pause).await?;
    drop(terminal);
    shop.declare(&routed(&shop, &migrating("edited")))?;

    let active: RunReport = shop.run(Action::Resume, id).answer().await?;
    paused.resume();
    assert_matches!(active.status, RunState::Running { attempt: 1, .. }, "{active}");

    let report: RunReport = shop.run(Action::Follow, id).answer().await?;
    let RunState::Succeeded { result } = &report.status else { return Err(report.to_string().into()) };
    assert!(variant::<releases::Outcome>(result.to_string().as_bytes())?.is_complete(), "{report}");
    assert_eq!(web.served(HOST).await?, "submitted");
    assert_eq!((order(&report), report.end), ((1..=report.cursor).map(|sequence| (1, sequence)).collect(), Some(report.cursor)));
    let missed = async |after: u64| -> Outcome<_> { Ok(order(&shop.run(Action::Follow, id).args(["--after", &after.to_string()]).answer().await?)) };
    assert_eq!([missed(report.cursor - 1).await?, missed(report.cursor).await?], [vec![(1, report.cursor)], Vec::new()]);
    Ok(())
}

// --- [LATE_RUNS]

#[tokio::test]
async fn a_run_resumed_late_names_the_newer_release_it_replaces_starts_only_a_dependency_that_is_gone_and_is_over_once_everything_was_released() -> Outcome {
    const API: &str = "app:api/process:web";
    let shop = Deployment::start("late").await?;
    let [web] = &shop.machines;
    let calling = |caller: &str, dependency: &str| {
        let api = site("api", dependency);
        let caller = app("web", image(BUSYBOX)).resources("api", &api).processes("web", httpd(caller));
        shop.backend().apps([api, caller]).environments(shop.production())
    };
    let submitted_without_a_key = async || -> Outcome<Uuid> {
        let RunHandle { id, .. } = shop.engine(&["apply", "production", "app:web", "--detach"]).env_remove("ZIRBANA_MACHINE_WEB_KEY").recorded().await?;
        let report: RunReport = shop.run(Action::Follow, id).answer().await?;
        assert_matches!(&report.status, RunState::Failed { .. }, "{report}");
        Ok(id)
    };
    let released = async |app: &str| -> Outcome<Uuid> {
        let applied = shop.engine(&["apply", "production", app]).report().await?;
        Ok(applied.outcome.release.ok_or_else(|| format!("{app} has no newer release"))?.revision.id)
    };
    shop.declare(&calling("submitted", "submitted"))?;
    let first = submitted_without_a_key().await?;
    shop.declare(&calling("newer", "submitted"))?;
    let caller = released("app:web").await?;
    shop.declare(&calling("newer", "newest"))?;
    released("app:api").await?;
    let running = web.copy(API).await?;
    let beside = resumed(&shop, first).await?;
    let left = web.copy(API).await?;

    shop.declare(&calling("submitted", "submitted"))?;
    let second = submitted_without_a_key().await?;
    shop.declare(&calling("submitted", "newer"))?;
    let called = released("app:api").await?;
    web.docker.stop_and_remove(&web.copy(API).await?).await?;
    let alone = resumed(&shop, second).await?;
    let page = web.inside(API, "cat /www/index.html").await?;
    assert_eq!(
        [(beside.supersedes, left), (alone.supersedes, page)],
        [(Some(caller), running), (Some(called), "submitted".to_owned())],
        "a dependency that runs stays, and one that is gone starts as the run has it: {beside}\n{alone}"
    );

    let covered = submitted_without_a_key().await?;
    shop.converge().await?;
    shop.run(Action::Resume, covered).refused(ExitCode::DataErr).await?;
    let told: RunReport = shop.run(Action::Follow, covered).answer().await?;
    assert_matches!(told.status, RunState::Failed { .. }, "a run that the whole release covers is still told: {told}");
    Ok(())
}

// --- [CLAIMS]

#[rstest]
#[case::in_its_migration(migrating, awaits_a_task)]
#[case::while_it_creates_a_copy(page, creates_a_component)]
#[tokio::test]
async fn a_run_that_lost_its_environment_touches_nothing_of_the_release_after_it(#[case] app: fn(&str) -> App, #[case] is_moment: fn(&Call) -> bool) -> Outcome {
    let shop = Deployment::start("takeover").await?;
    let [web] = &shop.machines;
    shop.deploy(&routed(&shop, &app("first"))).await?;

    shop.declare(&routed(&shop, &app("losing")))?;
    let losing = web.hold(&mut shop.engine(APPLY), Pause::before(0), is_moment).await?;
    shop.unlock().await?;
    shop.deploy(&routed(&shop, &app("next"))).await?;

    let observed = async || -> Outcome<_> {
        let containers = web.docker.summaries().await?.into_iter().map(|container| Some((container.id?, (container.names, container.state))));
        Ok(containers.collect::<Option<BTreeMap<_, _>>>().ok_or("Docker omitted the ID of a container")?)
    };
    let released = observed().await?;
    let (lost, events) = web.changes(losing.ended(WITHIN)).await?;
    assert_eq!(ExitCode::try_from(lost.status), Ok(ExitCode::TempFail), "a run that lost its environment says that it can be tried again: {lost:?}");
    assert_eq!(observed().await?, released, "the run left something behind: {events:?}\n{lost:?}");
    let touched = events.iter().filter(|event| released.keys().any(|id| event.contains(id.as_str()))).collect::<Vec<_>>();
    assert_eq!((touched, web.served(HOST).await?.as_str()), (Vec::new(), "next"), "{lost:?}");
    let ((), events) = web.changes(shop.converge()).await?;
    assert_eq!(events, Vec::<String>::new(), "the next apply has nothing to repair");
    Ok(())
}
