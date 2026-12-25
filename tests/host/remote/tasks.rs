use core::error::Error;
use core::pin::pin;
use std::sync::Arc;

use serde_json::json;
use zirbana_faults::{Fault, Line};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::{Machine, answering, app, routed};

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        let ended = until_awaited(&machine)?.until_killed(machine.engine(&["apply", "production"]).output()).await;
        assert!(ended.is_none(), "the controller is killed while the migration of {killed} runs: {ended:?}");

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
        machine.define(&json!([app("web", &json!({}), &processes)]), &routed("app:web/process:serve"))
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
    let ended = until_awaited(&machine)?.until_killed(machine.engine(&["apply", "production"]).output()).await;
    assert!(ended.is_none(), "the controller is killed while the migration runs: {ended:?}");
    let migration = machine.running().await?.into_values().find(|id| released.values().all(|held| held != id)).ok_or("no migration runs")?;
    machine.docker.remove(&migration).await?;
    repeats("a migration whose container was removed before its exit was read").await.map(drop)
}
