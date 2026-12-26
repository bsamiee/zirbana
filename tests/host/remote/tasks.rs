use core::error::Error;
use core::pin::pin;
use std::sync::Arc;

use hyper::Method;
use rstest::rstest;
use rustix::process::Signal;
use serde_json::{Value, json};
use zirbana_faults::{Fault, Line};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::{Machine, answering, app, internet};
use crate::support::{Report, interrupt_worker, succeeded};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn last_run(machine: &Machine, task: &str) -> Result<Value, Box<dyn Error>> {
    Ok(zirbana::decoding::read(succeeded(machine.engine(&["repeat", task, "production", "--json"]).output().await?)?.as_bytes())?)
}

fn until_awaited(machine: &Machine) -> Result<Arc<Line>, Box<dyn Error>> {
    let line = Arc::new(Line::new(Fault::Dropped, 0));
    machine.through(&line, |_, uri| uri.path().ends_with("/wait"))?;
    Ok(line)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_migration_runs_once_for_its_release_and_a_seed_once_for_its_database_also_when_the_controller_is_killed() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("tasks").await?;
    let release = |version: &str| {
        let inserting = |word: &str| {
            let statements = ["create table if not exists ran (word text)", &format!("insert into ran values ('{word}')"), "select pg_advisory_lock(1)"];
            json!(["sh", "-c", format!(r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "{}""#, statements.join(r#"" -c ""#))])
        };
        let processes = json!({
            "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } },
            "migrate": { "entry": inserting(version), "run": "release" },
            "fill": { "entry": inserting("seed"), "run": { "seed": "db" } }
        });
        let image = ServiceEngine::Postgres.image().to_string();
        machine.define(&json!([{ "id": "app:web", "source": { "image": { "reference": image } }, "resources": { "db": { "postgres": {} } }, "processes": processes }]), &json!({}))
    };
    release("first")?;
    machine.converge().await?;

    let mut gate = machine.postgres("web_db").await?;
    for (killed, next, expected) in [("second", "second", &["die"][..]), ("third", "fourth", &["die", "start", "die"][..])] {
        sqlx::query("select pg_advisory_lock(1)").execute(&mut gate).await?;
        release(killed)?;
        assert!(interrupt_worker(until_awaited(&machine)?.as_ref(), &mut machine.engine(&["apply", "production"]), Signal::KILL).await?, "the worker is killed during migration of {killed}");

        release(next)?;
        let line = until_awaited(&machine)?;
        let resumed = async {
            let mut applying = pin!(machine.converge());
            let early = line.until_killed(&mut applying).await;
            assert!(early.is_none(), "the apply of {next} waits for the migration of {killed}: {early:?}");
            sqlx::query("select pg_advisory_unlock(1)").execute(&mut gate).await?;
            applying.await
        };
        let ((), changes) = machine.changes(resumed).await?;
        let ran = changes.iter().filter(|change| change.contains(".app.web.migrate.")).filter_map(|change| change.split(' ').next()).filter(|action| ["start", "die"].contains(action));
        assert_eq!(ran.collect::<Vec<_>>(), expected, "{killed} ends before {next} migrates");
    }
    let ran: Vec<String> = sqlx::query_scalar("select word from ran order by ctid").fetch_all(&mut gate).await?;
    assert_eq!(ran, ["seed", "first", "second", "third", "fourth"]);
    Ok(())
}

#[tokio::test]
async fn a_migration_that_failed_or_is_lost_is_not_run_again_and_the_released_version_keeps_serving() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("refused").await?;
    let release = |word: &str, migration: &str, limit: &str| {
        let processes = json!({ "serve": answering(word), "migrate": { "entry": ["sh", "-c", migration], "run": "release", "timeout": limit } });
        machine.define(&json!([app("web", &json!({}), &processes)]), &machine.routed("app:web/process:serve"))
    };
    release("released", "true", "5m")?;
    machine.converge().await?;
    let released = machine.running().await?;
    let repeats = async |case: &str| -> Result<Vec<String>, Box<dyn Error>> {
        let [first, next] = [machine.apply().await?, machine.apply().await?];
        assert!(first.failures.iter().any(|failure| failure.contains("app:web/process:migrate")), "{case}: {first:?}");
        assert_eq!((&next.failures, next.withheld), (&first.failures, first.withheld), "{case}: the next apply repeats the result");
        assert_eq!((machine.served("example.org").await?.as_str(), machine.running().await?), ("released", released.clone()), "{case}");
        Ok(next.failures)
    };

    release("failed", "cat /proc/sys/kernel/random/uuid; exit 3", "5m")?;
    repeats("a migration that exits 3").await?;

    release("hanging", "sleep 600", "2s")?;
    let overdue = repeats("a migration that takes longer than it may").await?;
    assert!(overdue.iter().any(|failure| failure.contains("it passed its `timeout`")), "{overdue:?}");

    release("lost", "mkfifo /gate && read _ < /gate", "5m")?;
    assert!(interrupt_worker(until_awaited(&machine)?.as_ref(), &mut machine.engine(&["apply", "production"]), Signal::KILL).await?, "the worker is killed during migration");
    let migration = machine.running().await?.into_values().find(|id| released.values().all(|held| held != id)).ok_or("no migration runs")?;
    machine.docker.remove(&migration).await?;
    repeats("a migration whose container was removed before its exit was read").await?;
    let lost = last_run(&machine, "app:web/process:migrate").await?;
    assert_eq!((lost.pointer("/last/container"), lost.pointer("/last/exit"), lost.get("output")), (Some(&json!(migration)), Some(&Value::Null), None), "{lost}");
    Ok(())
}

#[rstest]
#[case::seed(json!({ "seed": "db" }))]
#[case::release(json!("release"))]
#[tokio::test]
async fn a_failed_task_holds_its_app_back_until_it_is_repeated(#[case] run: Value) -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("repeated").await?;
    let define = |script: &str| machine.define(&json!([app("web", &json!({ "db": { "postgres": {} } }), &json!({ "work": { "entry": ["sh", "-c", script], "run": run } }))]), &json!({}));
    let ran = async |arguments: &[&str], expected: (bool, usize, bool), case: &str| -> Result<(), Box<dyn Error>> {
        let (report, changes) = machine.changes(async { Report::read(&machine.engine(arguments).arg("--json").envs(internet()).output().await?) }).await?;
        let started = changes.iter().filter(|change| change.starts_with("start ") && change.contains(".app.web.work.")).count();
        let found = (report.released.contains("web"), started, report.failures.iter().any(|failure| failure.contains("refused")));
        assert_eq!(found, expected, "{case}: {report:?}");
        Ok(())
    };
    let work = "app:web/process:work";
    let (apply, repeat) = (["apply", "production"], ["repeat", work, "production"]);
    let again = [repeat.as_slice(), &["--apply"]].concat();
    let plan = machine.path("plan.json").display().to_string();
    define("echo refused; exit 3")?;
    ran(&apply, (false, 1, true), "the task fails").await?;
    ran(&apply, (false, 0, true), "its failure is reported again, and it does not run again").await?;
    let failed = last_run(&machine, work).await?;
    assert_eq!((failed.pointer("/last/exit"), failed.get("output")), (Some(&json!(3)), Some(&json!("refused"))), "{failed}");
    ran(&again, (false, 1, true), "once repeated, it runs from its beginning").await?;
    define("true")?;
    machine.saved(&repeat).await?;
    assert!(!fs_err::read_to_string(&plan)?.contains("refused"), "the saved file holds nothing the task printed");
    ran(&["apply", "--plan", plan.as_str()], (true, 1, false), "the corrected task runs, and its app is released").await?;
    ran(&apply, (false, 0, false), "nothing is left to do, and it does not run again").await?;
    let finished = machine.engine(&again).output().await?;
    assert_eq!(finished.status.code(), Some(65), "a task that ended with success is not repeated: {finished:?}");
    Ok(())
}

#[rstest]
#[case::failed("exit 3")]
#[case::running("sleep 8")]
#[tokio::test]
async fn a_task_of_an_app_that_moved_ends_where_it_started_before_the_next_release_runs_its_own(#[case] script: &str) -> Result<(), Box<dyn Error>> {
    let (web, edge) = tokio::join!(Machine::start("leaving"), Machine::start("entering"));
    let (web, edge) = (web?, edge?);
    edge.exec(&["sh", "-ec", "cat /proc/sys/kernel/random/uuid > /etc/boot && mount --bind /etc/boot /proc/sys/kernel/random/boot_id"])?;
    let define = |command: &str, on: &str| {
        let environment = json!({ "machines": [web.named("machine:web"), edge.named("machine:edge")], "place": [{ "workload": "app:web/process:work", "on": on }] });
        web.define(&json!([app("web", &json!({}), &json!({ "work": { "entry": ["sh", "-c", command], "run": "release" } }))]), &environment)
    };
    let applying = || {
        let mut command = web.engine(&["apply", "--json", "production"]);
        command.env("ZIRBANA_MACHINE_EDGE_KEY", &edge.key);
        command
    };
    define(script, "machine:web")?;
    assert!(interrupt_worker(until_awaited(&web)?.as_ref(), &mut applying(), Signal::KILL).await?, "the worker is killed during the task");
    web.reconnect()?;

    let entered = Arc::new(Line::intact());
    edge.through(&entered, |method, uri| {
        let is_removal = uri.query().is_some_and(|query| query.contains("condition=removed"));
        *method == Method::POST && !is_removal && ["/containers/create", "/wait"].iter().any(|call| uri.path().ends_with(call))
    })?;
    define("true", "machine:edge")?;
    let (report, changes) = web.changes(async { Report::read(&applying().output().await?) }).await?;
    assert_eq!((report.released.contains("web"), report.failures), (true, Vec::new()));
    assert_eq!(entered.met(), 2, "the machine it moved to creates and awaits its own task alone: {changes:?}");
    let left = web.docker.project_containers(&web.project).await?.into_iter().filter_map(|held| held.names).collect::<Vec<_>>();
    assert_eq!(left, Vec::<Vec<String>>::new(), "nothing of either task is left");
    Ok(())
}
