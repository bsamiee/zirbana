use core::assert_matches;
use core::error::Error;
use std::collections::BTreeSet;
use std::sync::Arc;

use itertools::Itertools;
use jiff::Timestamp;
use rustix::process::Signal;
use sqlx::Connection;
use sysexits::ExitCode;
use tokio::process::Command;
use uuid::Uuid;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Process, ProcessRun, Schedule, app, image, place, postgres};
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::inspection::{Recovery, Settlement};
use zirbana_deployment::requests::programs::{Status, WorkloadHistory, WorkloadRun};
use zirbana_deployment::requests::releases::Repetition;
use zirbana_docker::containers::events::{Action, ContainerEvent};
use zirbana_docker_tests::{Call, events_during};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::record::Record;
use zirbana_service_manager::runs::{Exit, ExitCause};

use crate::support::deployment::{APPLY, Deployment, HOST};
use crate::support::machines::{Machine, creates_a_component};
use crate::support::programs::{httpd, idle, site, unrouted};
use crate::support::stores::Login;
use crate::support::{BUSYBOX, Invocation, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const UNTIL_FINISHED: &str = "mkfifo /gate && read _ < /gate";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

pub(super) async fn finish(machine: &Machine, container: &str) -> Outcome {
    const OPEN: &str = "until test -p /gate; do sleep 0.05; done; (sleep 0.2; echo > /gate) >/dev/null 2>&1 &";
    machine.run(container, &["sh", "-c", OPEN]).await.map(drop)
}

fn started(events: &[ContainerEvent]) -> Vec<String> {
    let starts = events.iter().filter(|event| event.action == Action::Started);
    starts.filter_map(|event| Component::read(Some(&event.labels))).map(|component| component.to_string()).sorted().collect()
}

// --- [RUNS]

pub(super) fn outcome(run: &WorkloadRun) -> Result<(u32, bool, &str), String> {
    match &run.status {
        Status::Exited { exit: Some(Exit { status, cause }), output: Some(output), .. } => Ok((*status, *cause == Some(ExitCause::TimeLimit), output.trim_end())),
        _ => Err(format!("no outcome of {run:?}")),
    }
}

pub(super) async fn history<const MACHINES: usize>(shop: &Deployment<MACHINES>, workload: &str) -> Outcome<Vec<WorkloadRun>> {
    Ok(shop.answer::<WorkloadHistory>(&["workload", "runs", workload, "production", "--limit", "200"]).await?.runs)
}

pub(super) async fn ended<const MACHINES: usize>(shop: &Deployment<MACHINES>, workload: &str) -> Outcome<Vec<WorkloadRun>> {
    shop.until(WITHIN, async || history(shop, workload).await, |runs| !runs.is_empty() && !runs.iter().any(|run| run.status.is_pending())).await
}

fn request(shop: &Deployment, workload: &str, id: Uuid) -> Command { shop.engine(&["workload", "run", workload, "production", "--id", &id.to_string()]) }

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn gated() -> Process { script(UNTIL_FINISHED) }
pub(super) fn querying_later() -> Process { script(&format!(r#"{UNTIL_FINISHED} && psql "$ZIRBANA_DB_URL" -XqAt -c 'select 1'"#)).run(ProcessRun::manual()) }

fn script(line: &str) -> Process { Process::new().entry(["sh", "-c", line]) }
fn task(line: &str) -> Process { script(line).run(ProcessRun::release()) }

async fn deploy(shop: &Deployment, app: &App) -> Outcome { shop.deploy(&shop.backend().apps(app).environments(shop.production())).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REQUESTED_COMMANDS]

#[tokio::test]
async fn a_requested_command_runs_once_beside_a_deployment_and_keeps_its_outcome_when_its_caller_and_its_container_are_gone() -> Outcome {
    const RECEIPT: &str = "cat /proc/sys/kernel/random/uuid";
    let shop = Deployment::start("requested").await?;
    let [web] = &shop.machines;
    let export = script(&format!("{RECEIPT}; {UNTIL_FINISHED}; exit 37")).run(ProcessRun::manual());
    let settle = script(&format!("{RECEIPT}; exec sleep infinity")).run(ProcessRun::schedule(Schedule::new("0 2 * * * [Europe/Vienna]"))).timeout("5s");
    let app = app("web", image(BUSYBOX)).processes("export", export).processes("settle", settle);
    let [export, settle] = ["export", "settle"].map(|process| app.select(process).address());
    deploy(&shop, &app).await?;

    let abandoned = async |workload: &str| -> Outcome<(Uuid, String, String)> {
        let id = Uuid::new_v4();
        let mut caller = request(&shop, workload, id).start()?;
        let container = caller.until(shop.started(web, workload, Timestamp::UNIX_EPOCH)).await??;
        let receipt = shop.until(WITHIN, async || Ok(web.exec(&["docker", "logs", &container])?), |receipt| !receipt.is_empty()).await?;
        Ok((id, container, receipt))
    };
    let (exporting, settling) = tokio::join!(abandoned(&export), abandoned(&settle));
    let (exporting, settling) = (exporting?, settling?);
    let exited = async |container: &str| shop.until(WITHIN, async || Ok(web.docker.container(container).await?.and_then(|held| held.exit().cloned())), Option::is_some).await;
    let killed = exited(&settling.1).await?.ok_or("its exit is unknown")?;
    deploy(&shop, &app.processes("web", httpd("web").port(8080))).await?;
    finish(web, &exporting.1).await?;
    exited(&exporting.1).await?;

    for (workload, (id, container, receipt), (code, is_late)) in [(&export, &exporting, (37, false)), (&settle, &settling, (killed.status, true))] {
        web.docker.remove(container).await?;
        let expected = (code, is_late, receipt.as_str());
        let runs = ended(&shop, workload).await?;
        assert_matches!(runs.as_slice(), [run] if run.id == *id && run.due.is_none() && outcome(run)? == expected, "{runs:?}");
        let (repeated, events) = events_during(&web.docker, request(&shop, workload, *id).answer::<WorkloadRun>()).await?;
        let repeated = repeated?;
        assert_eq!((outcome(&repeated)?, started(&events)), (expected, Vec::new()), "the same request again: {repeated:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_removal_stops_the_commands_that_run_beside_one_that_docker_has_yet_to_start_and_then_that_one() -> Outcome {
    let shop = Deployment::start("removed").await?;
    let [web] = &shop.machines;
    let app = app("web", image(BUSYBOX)).processes("export", idle().run(ProcessRun::manual()));
    let export = app.select("export").address();
    deploy(&shop, &app).await?;
    let requested = |number: u128| request(&shop, &export, Uuid::from_u128(number));
    for number in [2, 3] {
        let (since, mut caller) = (Timestamp::now(), requested(number).start()?);
        caller.until(shop.started(web, &export, since)).await??;
    }
    let held = web.hold(&mut requested(1), Pause::before(0), Call::is_start).await?;
    held.command.signal(Signal::KILL)?;

    let mut removing = shop.engine(&["destroy", "production", "--workloads", "--apply"]).start()?;
    removing.until(shop.until(WITHIN / 2, async || web.addresses().await, Vec::is_empty)).await??;
    let _passing = held.resume();
    removing.text().await?;
    let runs = history(&shop, &export).await?;
    assert_matches!(&*runs.iter().map(outcome).collect::<Result<Vec<_>, _>>()?, [(1.., false, ""), (1.., false, ""), (1.., false, "")], "the removal stopped every command: {runs:?}");
    Ok(())
}

// --- [RELEASE_TASKS]

#[tokio::test]
async fn a_migration_runs_once_for_its_release_and_a_seed_once_for_its_database_whenever_the_worker_is_killed() -> Outcome {
    const SEED: &str = "app:web/process:fill";
    const MIGRATE: &str = "app:web/process:migrate";
    const SERVER_CONTAINERS: usize = 2;
    let shop = Deployment::start("migration").await?;
    let [web] = &shop.machines;
    let declare = |version: &str| {
        let inserting = |word: &str| {
            let statements = ["create table if not exists ran (word text)", &format!("insert into ran values ('{word}')"), "select pg_advisory_lock(1)"];
            script(&format!(r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "{}""#, statements.join(r#"" -c ""#)))
        };
        let app = app("web", image(ServiceEngine::Postgres.image().to_string())).resources("db", postgres());
        let app = app.processes("fill", inserting("seed").run(ProcessRun::seed("db"))).processes("migrate", inserting(version).run(ProcessRun::release())).processes("web", idle());
        shop.declare(&shop.backend().apps(app).environments(shop.production()))
    };
    let killed = async |version: &str, point: Arc<Failpoint>, is_moment: fn(&Call) -> bool| -> Outcome {
        declare(version)?;
        web.kill_worker(&mut shop.engine(APPLY), &point, is_moment).await
    };

    killed("first", Fault::CrashBefore.at(SERVER_CONTAINERS), creates_a_component).await?;
    let mut gate = Login::administrator(&shop.state().await?, "web_db", "web_db")?.through(web).await?.database().await?;
    let mut cut_off = async |version: &str, (task, word): (&str, &str), next: &str| -> Outcome {
        sqlx::query("select pg_advisory_lock(1)").execute(&mut gate).await?;
        killed(version, Fault::Cancellation.at(0), Call::is_start).await?;
        web.copy(task).await.map_err(|error| format!("{version} goes on without its worker: {error}"))?;

        declare(next)?;
        let held = web.hold(&mut shop.engine(APPLY), Pause::before(0), Call::is_wait).await?;
        let last = web.query("web_db", "select word from ran order by ctid desc limit 1").await?;
        assert_eq!(last, word, "the release of {next} waits for {task} of {version}");
        sqlx::query("select pg_advisory_unlock(1)").execute(&mut gate).await?;
        held.report().await?.whole()
    };
    cut_off("first", (SEED, "seed"), "first").await?;
    killed("second", Fault::CrashBefore.at(0), Call::is_start).await?;
    cut_off("third", (MIGRATE, "third"), "third").await?;
    cut_off("fourth", (MIGRATE, "fourth"), "fifth").await?;

    let ran = web.query("web_db", "select word from ran order by ctid").await?;
    assert_eq!(ran.lines().collect::<Vec<_>>(), ["seed", "first", "third", "fourth", "fifth"], "a task that started ends once, and one that never did leaves with its release");
    let left = web.docker.summaries().await?;
    assert_eq!(left.len(), SERVER_CONTAINERS + 1, "a container of a task stays behind: {left:?}");
    Ok(gate.close().await?)
}

#[tokio::test]
async fn a_lost_migration_holds_back_its_version_until_it_is_given_up_and_never_runs_again_by_itself() -> Outcome {
    const MIGRATE: &str = "app:web/process:migrate";
    let shop = Deployment::start("lost").await?;
    let [web] = &shop.machines;
    let migrate = MIGRATE.parse::<Address>()?;
    let migrating = |word: &str, migration: Process| {
        let app = site("web", word).processes("migrate", migration);
        shop.backend().apps(&app).environments(shop.serving(&app.select("web"), web))
    };
    shop.deploy(&migrating("released", task("true"))).await?;
    let released = web.components().await?;

    shop.declare(&migrating("lost", gated().run(ProcessRun::release())))?;
    web.kill_worker(&mut shop.engine(APPLY), &Fault::Cancellation.at(0), Call::is_start).await?;
    let migration = web.copy(MIGRATE).await?;
    let open = async || -> Outcome<Option<Uuid>> { Ok(shop.state().await?.record(&migrate).and_then(Record::open).map(|request| request.id)) };
    let request = open().await?.ok_or("the migration has no open request")?;
    let give_up = async || -> Outcome<(ExitCode, Settlement)> {
        let (exit, mut recovery) = shop.engine(&["state", "settle", "production", &request.to_string(), "--absent"]).answered::<Recovery>().await?;
        Ok((exit, recovery.resources.remove(&migrate).ok_or("the answer omits the migration")?))
    };
    assert_matches!(give_up().await?, (ExitCode::Unavailable, Settlement::Open { .. }), "a migration that still runs is not given up");
    assert_eq!(open().await?, Some(request));

    web.docker.remove(&migration).await?;
    let (refused, events) = events_during(&web.docker, shop.apply()).await?;
    let refused = refused?;
    assert!(refused.outcome.released.is_empty() && refused.failures().iter().any(|failure| failure.contains(MIGRATE)), "{refused:?}");
    assert_eq!(started(&events), Vec::<String>::new(), "nobody knows what the lost migration did, so it is not run again");
    assert_eq!((web.served(HOST).await?.as_str(), web.components().await?), ("released", released), "the released version goes on: {refused:?}");
    let Repetition { last, output, .. } = shop.answer(&["repeat", MIGRATE, "production"]).await?;
    assert_eq!((last.id, last.exit, output), (migration, None, None), "what is known of the lost migration");

    assert_matches!(give_up().await?, (ExitCode::Ok, Settlement::Closed { .. }), "nothing shows that it goes on");
    shop.deploy(&migrating("next", task("true"))).await?;
    assert_eq!((open().await?, web.served(HOST).await?.as_str()), (None, "next"), "the release after a migration that was given up");
    Ok(())
}

#[tokio::test]
async fn a_task_that_fails_or_hangs_holds_back_its_app_alone_until_it_is_corrected() -> Outcome {
    const SEED: &str = "app:seeded/process:fill";
    const INDEX: &str = "app:migrated/process:index";
    const MIGRATE: &str = "app:migrated/process:migrate";
    const HANG: &str = "app:hanging/process:migrate";
    const TASKS: [&str; 4] = [HANG, INDEX, MIGRATE, SEED];
    const NONE: &[&str] = &[];
    let shop = Deployment::start("repeated").await?;
    let [web] = &shop.machines;
    let hanging = app("hanging", image(BUSYBOX));
    let declare = |line: &str, hanging: App| {
        let seeded = app("seeded", image(BUSYBOX)).resources("db", postgres()).processes("fill", script(line).run(ProcessRun::seed("db")));
        let migrated = app("migrated", image(BUSYBOX)).processes("index", task("true")).processes("migrate", task(line));
        shop.declare(&shop.backend().apps([seeded, migrated, hanging, unrouted("beside", "served")]).environments(shop.production()))
    };
    let ran = async |arguments: &[&str]| -> Outcome<[Vec<&'static str>; 3]> {
        let (report, events) = events_during(&web.docker, shop.engine(arguments).report()).await?;
        let (report, started) = (report?, started(&events));
        let released = ["beside", "hanging", "migrated", "seeded"].into_iter().filter(|app| report.outcome.released.iter().any(|name| name.to_string() == *app));
        let started = started.iter().filter_map(|component| TASKS.into_iter().find(|task| task == component));
        let failing = TASKS.into_iter().filter(|task| report.failures().iter().any(|failure| failure.contains(task)));
        Ok([released.collect(), started.collect(), failing.collect()])
    };
    let apply = ["apply", "production"];
    let [again, migrating] = [SEED, MIGRATE].map(|task| ["repeat", task, "production", "--apply"]);

    declare("printf 're%s\\n' fused; exit 3", hanging.clone().processes("migrate", task("sleep 600").timeout("3s")))?;
    assert_eq!(ran(&apply).await?, [&["beside"][..], &TASKS, &[HANG, MIGRATE, SEED]], "an app needs all of its tasks, and no other one waits for them");
    assert_eq!(ran(&apply).await?, [NONE, NONE, &[HANG, MIGRATE, SEED]], "none runs again by itself, and each is still reported");
    let Repetition { last, output, .. } = shop.answer(&["repeat", SEED, "production"]).await?;
    assert_eq!((last.exit.map(|exit| exit.status), output.as_deref()), (Some(3), Some("refused")), "how the seed ended");
    assert_eq!(ran(&again).await?, [NONE, &[SEED], &[SEED]], "the seed runs again on request, and fails again");
    assert_eq!(ran(&migrating).await?, [NONE, &[MIGRATE], &[MIGRATE]], "so does a migration, without the one of its app that ended");

    declare("true", hanging.resources("db", postgres()).processes("migrate", task("true").timeout("5m")))?;
    assert_eq!(ran(&migrating).await?, [&["migrated"][..], &[INDEX, MIGRATE], NONE], "a corrected migration releases its app once it is repeated");
    assert_eq!(ran(&apply).await?, [&["hanging"][..], &[HANG], &[SEED]], "the next release runs its own migration, also with a database the failed one had not, and the seed waits to be repeated");
    shop.saved(&["repeat", SEED, "production"]).await?;
    let plan = shop.path("plan.json");
    assert!(!fs_err::read_to_string(&plan)?.contains("refused"), "the saved file holds nothing the task printed");
    assert_eq!(ran(&["apply", "--plan", plan.to_str().ok_or("the path of the plan is no text")?]).await?, [&["seeded"][..], &[SEED], NONE], "the corrected seed releases its app");
    assert_eq!(ran(&apply).await?, [NONE; 3], "nothing is left to do");
    shop.engine(&again).refused(ExitCode::DataErr).await?;
    Ok(())
}

#[tokio::test]
async fn tasks_of_an_app_that_moved_end_where_they_started_before_the_next_release_runs_its_own() -> Outcome {
    let shop = Deployment::on("moving", ["edge", "web"]).await?;
    let [entering, leaving] = &shop.machines;
    let declare = |tasks: [Process; 2], on: &Machine| {
        let [failing, running] = tasks;
        let apps = [("failing", failing), ("running", running)].map(|(name, migration)| app(name, image(BUSYBOX)).processes("migrate", migration));
        let places = apps.each_ref().map(|app| place(app.select("migrate")).on(on));
        shop.declare(&shop.backend().apps(apps).environments(shop.production().place(places)))
    };
    let tasks = ["app:failing/process:migrate", "app:running/process:migrate"];
    let [_, running] = tasks;
    declare([task("exit 3"), gated().run(ProcessRun::release())], leaving)?;
    leaving.kill_worker(&mut shop.engine(APPLY), &Fault::Cancellation.at(1), Call::is_start).await?;

    declare([task("true"), task("true")], entering)?;
    let command = leaving.copy(running).await?;
    let awaited = command.clone();
    let moving = async {
        let held = leaving.hold(&mut shop.engine(APPLY), Pause::before(0), move |call| matches!(call, Call::Wait { container, .. } if *container == awaited)).await?;
        let finished = Timestamp::now();
        finish(leaving, &command).await?;
        Ok::<_, Box<dyn Error>>((held.report().await?, finished))
    };
    let (moved, events) = events_during(&entering.docker, moving).await?;
    let (report, finished) = moved?;
    let (early, late) = events.into_iter().partition::<Vec<_>, _>(|event| event.at < finished);
    assert!(!started(&early).iter().any(|task| task == running), "the task runs on both machines at once: {early:?}");
    assert_eq!((report.outcome.released.iter().map(AsRef::<str>::as_ref).collect::<BTreeSet<_>>(), report.failures()), (BTreeSet::from(["failing", "running"]), Vec::new()));
    assert_eq!([early, late].iter().flat_map(|events| started(events)).sorted().collect::<Vec<_>>(), tasks, "each task runs once where its app moved");
    assert_eq!(leaving.docker.summaries().await?.len(), 0, "nothing of either task is left");
    Ok(())
}
