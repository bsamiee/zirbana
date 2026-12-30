use core::assert_matches;
use core::error::Error;
use std::io;

use hyper::{Method, Uri};
use rstest::rstest;
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::literal;
use zirbana::reference::{Address, Id, Kind};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::Definition;
use zirbana_deployment::host::Run;
use zirbana_deployment::releases::rollback::{self, RestoreError, Restored, Rollback};
use zirbana_deployment::state::Committed;
use zirbana_faults::Fault;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, answering, app, internet, unrouted};
use crate::support::machines::{creates_a_component, writes_the_routes};
use crate::support::{interrupt_worker, succeeded, variant};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct History {
    revisions: Vec<Committed>,
}

#[derive(Debug, Deserialize)]
struct Resumed {
    rollback: Option<Uuid>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "example.org";

const SERVE: &str = "app:web/process:serve";

const BLOG: &str = "app:blog/process:serve";

const TASKS: &str = "/history/tasks";

fn keeping_history(process: Value) -> Value { with(process, &json!({ "mounts": { "/history": "volume:history" } })) }

fn task(name: &str, status: u8) -> Value { keeping_history(json!({ "entry": ["sh", "-c", format!("echo {name} >> {TASKS} && exit {status}")], "run": "release" })) }

fn define(shop: &Deployment, word: &str, beside: &Value) -> io::Result<()> {
    let blog = app("blog", &json!({}), &json!({ "serve": keeping_history(unrouted("blog")) }));
    let web = app("web", &json!({}), &with(json!({ "serve": answering(word) }), beside));
    shop.define(&json!([blog, web]), &with(shop.routed(SERVE), &json!({ "volumes": [{ "id": "volume:history" }] })))
}

async fn released_twice(purpose: &str) -> Result<Deployment, Box<dyn Error>> {
    let shop = Deployment::start(purpose).await?;
    define(&shop, "first", &json!({ "index": task("index", 0), "migrate": task("migrate", 0) }))?;
    shop.converge().await?;
    define(&shop, "second", &json!({ "index": unrouted("index") }))?;
    shop.converge().await?;
    Ok(shop)
}

// --- [ROLLBACKS]

async fn cut_off(shop: &Deployment, arguments: &[&str], fault: Fault, is_effect: fn(&Method, &Uri) -> bool) -> Result<(), Box<dyn Error>> {
    let ([web], point) = (&shop.machines, fault.at(0));
    let _docker = web.intercept(&point, is_effect)?;
    let is_killed = interrupt_worker(&point, &mut shop.engine(arguments), Signal::KILL).await?;
    is_killed.ok_or_else(|| format!("{arguments:?} ended before {point}").into())
}

pub(super) async fn roll_back(shop: &Deployment, arguments: &[&str]) -> Result<(), Box<dyn Error>> {
    let mut command = shop.engine(&[&["rollback", "production", "--apply"][..], arguments].concat());
    succeeded(timeout(WITHIN, command.envs(internet()).output()).await??).map(drop)
}

async fn require_refusal(shop: &Deployment, release: Uuid, is_expected: impl Fn(&RestoreError) -> bool) -> Result<(), Box<dyn Error>> {
    let host = shop.host()?;
    let run = Run::new("rollback", host.started);
    let definition = Definition::load(&run, &host).await?;
    let planned = Box::pin(rollback::plan(&run, definition.document(), &literal!(Name, "production"), &host, Some(release))).await;
    matches!(&planned, Err(DeploymentError::Foreign(error)) if error.downcast_ref().is_some_and(&is_expected))
        .ok_or_else(|| format!("expected a refused rollback to {release}, got {planned:?}").into())
}

fn refused_by(task: &Address) -> impl Fn(&RestoreError) -> bool { move |refusal| matches!(refusal, RestoreError::UnresolvedEffects(owner) if **owner == *task) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTIONS]

#[rstest]
#[case::before_its_task(&json!({ "migrate": task("later", 0) }), Fault::CrashBefore, creates_a_component)]
#[case::while_it_switched_its_routes(&json!({}), Fault::CrashAfter, writes_the_routes)]
#[tokio::test]
async fn a_rollback_after_an_apply_that_was_cut_off_returns_the_last_finished_release(
    #[case] beside: &Value,
    #[case] fault: Fault,
    #[case] is_effect: fn(&Method, &Uri) -> bool,
) -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("unfinished").await?;
    let [web] = &shop.machines;
    define(&shop, "finished", &json!({ "migrate": task("migrate", 0) }))?;
    shop.converge().await?;
    let blog = web.copy(BLOG).await?;
    define(&shop, "unfinished", beside)?;
    cut_off(&shop, &["apply", "production"], fault, is_effect).await?;

    roll_back(&shop, &[]).await?;
    assert_eq!((web.served(HOST).await?.as_str(), web.copy(BLOG).await?), ("finished", blog.clone()), "the changed app returns, and the one beside it runs on");
    assert_eq!(web.read(&blog, TASKS).await?, "migrate\n", "the task of the finished release ran once, and that of the other one never");
    Ok(())
}

#[tokio::test]
async fn a_rollback_that_was_cut_off_goes_on_to_the_same_release_and_repeats_none_of_its_tasks() -> Result<(), Box<dyn Error>> {
    let shop = released_twice("continued").await?;
    let [web] = &shop.machines;
    let blog = web.copy(BLOG).await?;
    cut_off(&shop, &["rollback", "production", "--apply"], Fault::CrashAfter, writes_the_routes).await?;

    roll_back(&shop, &[]).await?;
    assert_eq!((web.served(HOST).await?.as_str(), web.copy(BLOG).await?), ("first", blog.clone()), "the changed app returns, and the one beside it runs on");
    let index = "app:web/process:index".parse::<Address>()?;
    assert_eq!(web.components().await?.into_keys().find(|address| index.contains(address)), None, "the first release ran this process as a task");
    assert_eq!(web.read(&blog, TASKS).await?, "index\nmigrate\n", "each task ran once, with its own release");
    Ok(())
}

// --- [TARGETS]

#[tokio::test]
async fn a_reviewed_rollback_returns_the_release_before_and_the_next_one_returns_forward() -> Result<(), Box<dyn Error>> {
    let shop = released_twice("reviewed").await?;
    let [web] = &shop.machines;
    shop.saved(&["rollback", "production"]).await?;
    succeeded(shop.replayed().await?)?;
    assert_eq!(web.served(HOST).await?, "first");
    let (_, events) = web.changes(async { succeeded(shop.replayed().await?) }).await?;
    assert_eq!((events, web.served(HOST).await?.as_str()), (Vec::new(), "first"), "a finished rollback repeats without a change");
    roll_back(&shop, &[]).await?;
    assert_eq!(web.served(HOST).await?, "second");
    Ok(())
}

#[tokio::test]
async fn a_rollback_to_the_release_that_runs_brings_back_a_lost_copy_and_holds_the_next_delivery() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("current").await?;
    let [web] = &shop.machines;
    define(&shop, "first", &json!({}))?;
    shop.converge().await?;
    let History { revisions } = shop.answer(&["state", "history", "production"]).await?;
    let current = revisions.iter().find_map(|committed| committed.apps.get(&"app:web".parse::<Id<{ Kind::App }>>().ok()?).copied()).ok_or_else(|| format!("no release of the app in {revisions:?}"))?;
    web.docker.remove(&web.copy(SERVE).await?).await?;

    roll_back(&shop, &["--to", &current.to_string()]).await?;
    web.copy(SERVE).await?;
    assert_eq!(web.served(HOST).await?, "first");
    let History { revisions } = shop.answer(&["state", "history", "production", "--limit", "1"]).await?;
    let [Committed { release, .. }] = revisions.as_slice() else { return Err(format!("expected the newest release, found {revisions:?}").into()) };
    assert_eq!(release.restores, Some(current), "the history tells the rollback from an apply");
    let Resumed { rollback } = shop.answer(&["release", "resume", "production"]).await?;
    assert_eq!(rollback, Some(release.revision.id), "no delivery replaces what an operator chose until they allow it");
    Ok(())
}

// --- [REFUSALS]

#[tokio::test]
async fn an_app_returns_to_a_release_unless_a_later_task_of_its_own_can_have_changed_its_data() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("tasks").await?;
    let plain = |word: &str| app("api", &json!({}), &json!({ "serve": unrouted(word) }));
    let migrating = |name: &str, word: &str, status: u8| app(name, &json!({}), &json!({ "serve": unrouted(word), "migrate": task(word, status) }));
    let release = |apps: Value| shop.define(&apps, &json!({ "volumes": [{ "id": "volume:history" }] }));
    let [api, web, feed] = ["app:api", "app:web", "app:feed"].try_map(str::parse::<Id<{ Kind::App }>>)?;
    let [web_task, feed_task] = ["app:web/process:migrate", "app:feed/process:migrate"].try_map(str::parse::<Address>)?;
    release(json!([plain("one"), migrating("web", "one", 0), migrating("feed", "one", 0)]))?;
    shop.converge().await?;
    let History { revisions } = shop.answer(&["state", "history", "production"]).await?;
    let [Committed { apps, .. }] = revisions.as_slice() else { return Err(format!("expected one release, found {revisions:?}").into()) };
    let [api_release, web_release, feed_release] = [&api, &web, &feed].try_map(|app| apps.get(app).copied().ok_or_else(|| format!("the release misses {app}: {apps:?}")))?;

    release(json!([plain("two"), migrating("web", "two", 1), migrating("feed", "two", 0)]))?;
    let report = shop.apply().await?;
    assert!(report.released.iter().eq(["api", "feed"]), "the failed task holds back its own app alone: {report:?}");
    let mut returning = shop.engine(&["rollback", "production", "--to", &api_release.to_string(), "--json"]);
    let returning: Rollback = variant(succeeded(timeout(WITHIN, returning.envs(internet()).output()).await??)?.as_bytes())?;
    assert_matches!(returning.apps().get(&api), Some(&Restored { from: Some(from), to: Some(to) }) if from != to && to == api_release);
    require_refusal(&shop, web_release, refused_by(&web_task)).await?;
    require_refusal(&shop, feed_release, refused_by(&feed_task)).await?;

    release(json!([plain("two"), migrating("feed", "two", 0)]))?;
    shop.converge().await?;
    require_refusal(&shop, web_release, refused_by(&web_task)).await
}

#[tokio::test]
async fn a_rollback_leaves_the_schema_and_returns_only_a_release_that_works_with_it() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "create table note (id int primary key);";
    const SECOND: &str = "-- A note has a text\ncreate table note (id int primary key, body text);";
    const UNAPPLIED: &str = "create table note (id int primary key, body text, unapplied text);";
    let shop = Deployment::start("schema").await?;
    let [web] = &shop.machines;
    let folder = shop.author.path().join("sql");
    fs_err::create_dir(&folder)?;
    let write = |schema: &str| fs_err::write(folder.join("note.sql"), schema);
    let resources = json!({ "db": { "postgres": { "structure": { "folder": "sql" } } } });
    for (word, schema) in [("one", FIRST), ("two", SECOND)] {
        write(schema)?;
        shop.define(&json!([app("web", &resources, &json!({ "serve": unrouted(word) }))]), &json!({}))?;
        shop.converge().await?;
    }
    let columns = || web.query("web_db", "SELECT attnum, attname FROM pg_attribute WHERE attrelid = 'note'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum");
    let served = async || {
        let copy = web.copy(SERVE).await?;
        web.read(&copy, "/www/index.html").await
    };

    write(UNAPPLIED)?;
    shop.saved(&["rollback", "production"]).await?;
    succeeded(shop.engine(&["apply", "--plan"]).arg(shop.path("plan.json")).envs(internet()).output().await?)?;
    assert_eq!((served().await?.as_str(), columns().await?.as_str()), ("one", "1|id\n2|body"), "the first release never names the column that came after it");

    write(FIRST)?;
    let dropping = json!({ "db": { "postgres": { "structure": { "folder": "sql", "allow": { "drop-column": ["public.note.body"] } } } } });
    shop.define(&json!([app("web", &dropping, &json!({ "serve": unrouted("three") }))]), &json!({}))?;
    shop.converge().await?;
    assert_eq!(columns().await?, "1|id\n2|body", "a rollback led to the second release until this one ran, so its column stayed");
    shop.converge().await?;
    let History { revisions } = shop.answer(&["state", "history", "production"]).await?;
    let app = "app:web".parse::<Id<{ Kind::App }>>()?;
    let second = revisions.iter().rev().nth(1).and_then(|committed| committed.apps.get(&app)).ok_or_else(|| format!("the history misses the second release: {revisions:?}"))?;
    let refused = timeout(WITHIN, shop.engine(&["rollback", "production", "--to", &second.to_string(), "--apply"]).envs(internet()).output()).await??;
    let reported = format!("{}{}", str::from_utf8(&refused.stdout)?, str::from_utf8(&refused.stderr)?);
    assert_eq!((refused.status.success(), reported.contains("no longer works with the database")), (false, true), "the second release uses that column: {reported}");
    assert_eq!((served().await?.as_str(), columns().await?.as_str()), ("three", "1|id"), "the release that dropped the column serves on");
    Ok(())
}
