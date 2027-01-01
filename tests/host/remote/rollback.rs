use sysexits::ExitCode;
use zirbana::reference::{Id, Kind};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, Process, ProcessRun, Structure, StructureAllow, app, image, postgres, volume};
use zirbana_deployment::inspection::History;
use zirbana_deployment::releases::redeployment::Resumed;
use zirbana_deployment::state::Committed;
use zirbana_docker_tests::Call;
use zirbana_faults::Fault;

use crate::support::deployment::{Deployment, HOST};
use crate::support::machines::creates_a_component;
use crate::support::programs::{httpd, idle, site, unrouted};
use crate::support::{BUSYBOX, Invocation};

// --- [VALUES] --------------------------------------------------------------------------

const TASKS: &str = "/history/tasks";

// --- [FIXTURES] ------------------------------------------------------------------------

fn task(name: &str) -> Process { Process::new().entry(["sh", "-c", &format!("echo {name} >>{TASKS}")]).run(ProcessRun::release()).mounts("/history", volume("history")) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rollback_returns_what_it_names_after_an_apply_or_a_rollback_was_cut_off_repeats_none_of_their_tasks_and_holds_the_next_delivery() -> Outcome {
    const ROLL_BACK: &[&str] = &["rollback", "production", "--apply"];
    let shop = Deployment::start("returned").await?;
    let [web] = &shop.machines;
    let blog = app("blog", image(BUSYBOX)).processes("web", httpd("blog").mounts("/history", volume("history")));
    let declaring = |word: &str, beside: &[(&str, Process)]| {
        let page = beside.iter().fold(site("web", word), |page, (name, process)| page.processes(*name, process));
        shop.backend().apps([&blog, &page]).environments(shop.serving(&page.select("web"), web).volumes(volume("history")))
    };
    shop.deploy(&declaring("first", &[("index", task("index")), ("migrate", task("migrate"))])).await?;
    shop.deploy(&declaring("second", &[("index", idle())])).await?;
    let copy = web.copy(blog.address()).await?;
    let returned = async |version: &str| -> Outcome {
        let seen = [web.served(HOST).await?, web.copy(blog.address()).await?, web.read(&copy, TASKS).await?];
        assert_eq!(seen, [version, &copy, "index\nmigrate\n"], "the app is back, the one beside it runs on, and each task ran once, with its own release");
        Ok(())
    };

    let unfinished = [(declaring("third", &[("migrate", task("later"))]), Fault::CrashBefore, creates_a_component as fn(&Call) -> bool), (declaring("third", &[]), Fault::CrashAfter, Call::is_upload)];
    for (version, fault, is_moment) in unfinished {
        shop.declare(&version)?;
        web.kill_worker(&mut shop.engine(&["apply", "production"]), &fault.at(0), is_moment).await?;
        shop.engine(ROLL_BACK).text().await?;
        returned("second").await?;
    }
    web.kill_worker(&mut shop.engine(ROLL_BACK), &Fault::CrashAfter.at(0), Call::is_upload).await?;
    shop.engine(ROLL_BACK).text().await?;
    returned("first").await?;
    assert_eq!(web.newest("app:web/process:index").await?, None, "the first release ran this process as a task");

    shop.saved(&["rollback", "production"]).await?;
    shop.replay().text().await?;
    returned("second").await?;
    let (_, events) = web.changes(async { shop.replay().text().await }).await?;
    assert_eq!(events, [], "a finished rollback repeats without a change");

    let current = shop.last_release().await?.apps.get(&"app:web".parse::<Id<{ Kind::App }>>()?).copied().ok_or("the newest release has no version of the app")?;
    let running = web.addresses().await?.len();
    web.docker.remove(&web.copy("app:web/process:web").await?).await?;
    shop.engine(ROLL_BACK).args(["--to", &current.to_string()]).text().await?;
    returned("second").await?;
    assert_eq!(web.addresses().await?.len(), running, "a rollback to the release that runs brings the lost copy back");
    let Committed { release, .. } = shop.last_release().await?;
    assert_eq!(release.restores, Some(current), "the history tells the rollback from an apply");
    let Resumed { rollback, .. } = shop.answer(&["release", "resume", "production"]).await?;
    assert_eq!(rollback, Some(release.revision.id), "no delivery replaces what an operator chose until they allow it");
    Ok(())
}

#[tokio::test]
async fn a_rollback_leaves_the_schema_and_returns_only_a_release_that_works_with_it() -> Outcome {
    const FIRST: &str = "create table note (id int primary key);";
    const SECOND: &str = "-- A note has a text\ncreate table note (id int primary key, body text);";
    const UNAPPLIED: &str = "create table note (id int primary key, body text, unapplied text);";
    const COLUMNS: &str = "SELECT attnum, attname FROM pg_attribute WHERE attrelid = 'note'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum";
    let shop = Deployment::start("schema").await?;
    let [web] = &shop.machines;
    let declaring = |word: &str, schema: &str, structure: Structure| -> Outcome<Backend> {
        shop.write("sql/note.sql", schema)?;
        Ok(shop.backend().apps(unrouted("web", word).resources("db", postgres().structure(structure))).environments(shop.production()))
    };
    let standing = async || -> Outcome<[String; 2]> { Ok([web.inside("app:web", "cat /www/index.html").await?, web.query("web_db", COLUMNS).await?]) };
    for (word, schema) in [("one", FIRST), ("two", SECOND)] {
        shop.deploy(&declaring(word, schema, Structure::new("sql"))?).await?;
    }

    shop.write("sql/note.sql", UNAPPLIED)?;
    shop.saved(&["rollback", "production"]).await?;
    shop.replay().current_dir(&shop.root).text().await?;
    assert_eq!(standing().await?, ["one", "1|id\n2|body"], "the first release never names the column that came after it");

    let dropping = Structure::new("sql").allow(StructureAllow::new().drop_column("public.note.body"));
    shop.deploy(&declaring("three", FIRST, dropping)?).await?;
    assert_eq!(standing().await?, ["three", "1|id\n2|body"], "a rollback led to the second release until this one ran, so its column stayed");
    shop.converge().await?;
    let History { revisions, .. } = shop.answer(&["state", "history", "production"]).await?;
    let second = revisions.iter().rev().nth(1).and_then(|committed| committed.apps.values().next()).ok_or_else(|| format!("the history misses the second release: {revisions:?}"))?;
    let refusal = shop.engine(&["rollback", "production", "--apply", "--to", &second.to_string()]).refused(ExitCode::DataErr).await?;
    assert!(refusal.contains("no longer works with the database"), "the second release uses that column: {refusal}");
    assert_eq!(standing().await?, ["three", "1|id"], "the release that dropped the column serves on");
    Ok(())
}
