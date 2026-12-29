use core::error::Error;
use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;

use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use itertools::Itertools;
use jiff::Timestamp;
use rstest::rstest;
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use sysexits::ExitCode;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_faults::{Fault, Line};
use zirbana_postgres::schema::changes::Step;
use zirbana_provisioning::graph::{Change, DataEffect};
use zirbana_provisioning::record::Record;
use zirbana_state::{Holder, Scope, StateFailure};

use crate::support::machine::{Machine, app, loopback_server, unrouted};
use crate::support::{BUSYBOX, Report, interrupt_worker, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(super) struct Reviewed {
    pub(super) changes: Vec<Change<Address, Value>>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn define(machine: &Machine, database: &Value) -> io::Result<()> {
    let serve = json!({ "entry": ["sh", "-c", "hostname; exec httpd -f -p 8080"], "keep": { "ready": { "tcp": 8080 }, "stop": { "signal": "KILL", "within": "1s" } } });
    let environment = json!({
        "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:web"] }],
        "place": [{ "workload": "app:web/process:serve", "on": "machine:web", "replicas": 2 }]
    });
    machine.define(&json!([app("web", &json!({ "db": { "postgres": database } }), &json!({ "serve": serve }))]), &environment)
}

async fn applied(purpose: &str) -> Result<Machine, Box<dyn Error>> {
    let machine = Machine::start(purpose).await?;
    define(&machine, &json!({}))?;
    machine.saved(&["plan", "production"]).await?;
    succeeded(machine.replayed().await?)?;
    Ok(machine)
}

async fn removed(machine: &Machine, container: &str) -> Result<(), Box<dyn Error>> { Ok(machine.docker.remove(container).await?) }

async fn replaced(machine: &Machine, container: &str) -> Result<(), Box<dyn Error>> {
    let held = machine.docker.container(container).await?.and_then(|held| held.config).ok_or_else(|| format!("nothing runs as `{container}`"))?;
    let command = ["sleep", "infinity"].map(str::to_owned);
    let body = ContainerCreateBody { image: Some(BUSYBOX.to_owned()), cmd: Some(command.into()), labels: held.labels, stop_timeout: Some(1), ..ContainerCreateBody::default() };
    removed(machine, container).await?;
    machine.docker.api().create_container(Some(CreateContainerOptions { name: Some(container.to_owned()), ..CreateContainerOptions::default() }), body).await?;
    Ok(machine.docker.api().start_container(container, None).await.map(drop)?)
}

async fn posts(database: &mut PgConnection) -> Result<Value, Box<dyn Error>> {
    let rows: String = sqlx::query_scalar("SELECT json_agg(posts ORDER BY id)::text FROM posts").fetch_one(database).await?;
    Ok(read(rows.as_bytes())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_saved_plan_records_an_existing_engine_once_even_when_nothing_needs_installation() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("saved-engine").await?;
    machine.define(&json!([]), &json!({}))?;
    machine.saved(&["plan", "production"]).await?;
    Report::read(&machine.replayed().await?)?.whole()?;
    let runtime = "machine:web/runtime".parse::<Address>()?;
    let state = machine.state().await?;
    state.record(&runtime).and_then(Record::basis).ok_or("the observed engine has no standing request")?;
    state.applied().ok_or("the first deployment was not recorded")?;

    Report::read(&machine.replayed().await?)?.whole()?;
    assert_eq!(machine.state().await?.fingerprint()?, state.fingerprint()?);
    Ok(())
}

#[tokio::test]
async fn a_saved_app_release_starts_an_absent_dependency_and_replays_without_replacing_it() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("saved-dependency").await?;
    let serve = loopback_server()?;
    let api = app("api", &json!({}), &json!({ "serve": serve("api") }));
    let web = app("web", &json!({ "api": { "process": "app:api/process:serve" } }), &json!({ "serve": unrouted("web") }));
    machine.define(&json!([api, web]), &json!({}))?;
    machine.saved(&["plan", "production", "app:web"]).await?;
    Report::read(&machine.replayed().await?)?.whole()?;
    let partial = machine.state().await?;
    let release = partial.history().next().ok_or("the reviewed apps have no release")?;
    assert_eq!((partial.is_operated(), release.covers), (false, BTreeSet::from([literal!(Name, "api"), literal!(Name, "web")])));

    let running = machine.running().await?;
    let (replayed, changed) = machine.changes(async { Report::read(&machine.replayed().await?) }).await?;
    replayed.whole()?;
    assert!(changed.is_empty(), "{changed:?}");
    assert_eq!(machine.running().await?, running);

    machine.saved(&["plan", "production"]).await?;
    Report::read(&machine.replayed().await?)?.whole()?;
    let operated = machine.state().await?;
    assert!(operated.is_operated(), "the first whole deployment must activate controller duties even when all apps already run");
    Report::read(&machine.replayed().await?)?.whole()?;
    assert_eq!((machine.state().await?.fingerprint()?, machine.running().await?), (operated.fingerprint()?, running));
    Ok(())
}

#[tokio::test]
async fn a_saved_caller_cannot_publish_its_running_dependency_or_restart_it_after_loss() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("saved-caller").await?;
    let serve = loopback_server()?;
    let api = app("api", &json!({}), &json!({ "serve": serve("api") }));
    machine.define(&json!([api]), &json!({}))?;
    machine.converge().await?;
    let release = "app:api/release".parse::<Address>()?;
    let prior = machine.state().await?.record(&release).and_then(Record::basis).ok_or("no release for the running dependency")?;

    let web = app("web", &json!({ "api": { "process": "app:api/process:serve" } }), &json!({ "serve": unrouted("web") }));
    let routes = json!({
        "ingress": { "machine": "machine:web" },
        "zone": { "cloudflare.zone": { "id": "zone:example.org", "credential": "API" } },
        "routes": [{ "target": "app:api/process:serve", "edge": { "cloudflare.tunnel": { "credential": "EDGE" } } }]
    });
    machine.define(&json!([api, web]), &routes)?;
    machine.saved(&["plan", "production", "app:web"]).await?;
    Report::read(&machine.replayed().await?)?.whole()?;
    let state = machine.state().await?;
    let committed = state.history().next().ok_or("no release for the caller")?;
    assert_eq!(committed.covers, BTreeSet::from([literal!(Name, "web")]));
    assert_eq!(state.record(&release).and_then(Record::basis), Some(prior));
    assert!(state.record(&"zone:example.org/tunnel".parse()?).is_none());

    removed(&machine, &machine.project.container_name("app.api.serve.1")).await?;
    let (refused, changed) = machine.changes(machine.replayed()).await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "{}", String::from_utf8_lossy(&refused.stderr));
    assert!(changed.is_empty(), "{changed:?}");
    assert_eq!(machine.state().await?.fingerprint()?, state.fingerprint()?);
    Ok(())
}

#[tokio::test]
async fn a_saved_app_release_does_not_read_an_unrelated_daemon_binary() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("saved-daemon").await?;
    let deployed = json!({ "id": "daemon:exporter", "command": ["sleep", "infinity"] });
    machine.define(&json!([]), &json!({ "daemons": [deployed] }))?;
    machine.converge().await?;
    let exporter = "daemon:exporter".parse::<Address>()?;
    let original = machine.state().await?.record(&exporter).and_then(Record::basis).ok_or("the installed daemon has no standing request")?;
    let web = app("web", &json!({ "hot": { "cache": {} } }), &json!({ "serve": unrouted("web") }));
    let daemon = json!({ "id": "daemon:exporter", "command": ["exporter"], "binary": { "file": "./bin/exporter" } });
    machine.define(&json!([web]), &json!({ "daemons": [daemon] }))?;
    machine.saved(&["plan", "production", "app:web"]).await?;
    Report::read(&machine.replayed().await?)?.whole()?;
    let state = machine.state().await?;
    assert_eq!(state.record(&exporter).and_then(Record::basis), Some(original));
    let release = "app:web/release".parse::<Address>()?;
    state.record(&release).and_then(Record::basis).ok_or("the selected app has no release")?;
    Ok(())
}

#[tokio::test]
async fn a_saved_plan_applies_from_another_checkout_and_its_replay_changes_nothing() -> Result<(), Box<dyn Error>> {
    let machine = applied("saved-replay").await?;
    let (running, basis) = (machine.running().await?, machine.state().await?.fingerprint()?);
    assert_eq!(running.keys().collect::<Vec<_>>(), ["app.web.serve.1", "app.web.serve.2", "rows", "rows-pgbouncer"]);

    let (_, changed) = machine.changes(async { succeeded(machine.replayed().await?) }).await?;
    assert_eq!((changed, machine.running().await?), (Vec::new(), running));
    assert_eq!(machine.state().await?.fingerprint()?, basis, "the replay records no release of its own");
    Ok(())
}

#[rstest]
#[case::recorded(true)]
#[case::not_yet_recorded(false)]
#[tokio::test]
async fn an_interrupted_release_resumes_from_another_checkout_on_the_database_it_created(#[case] is_recorded: bool) -> Result<(), Box<dyn Error>> {
    let (machine, line) = (Machine::start("saved-resume").await?, Arc::new(Line::new(Fault::KilledBefore, 0)));
    define(&machine, &json!({}))?;
    machine.saved(&["plan", "production"]).await?;
    machine.through(&line, |_, uri| uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".app.")))?;
    let mut apply = machine.engine(&["apply", "--plan"]);
    assert!(interrupt_worker(&line, apply.arg(machine.path("plan.json")), Signal::KILL).await?, "the worker is interrupted at app creation");
    machine.reconnect()?;
    sqlx::raw_sql("SET ROLE web_db; CREATE TABLE kept AS SELECT 'kept' AS word").execute(&mut machine.postgres("web_db").await?).await?;
    let (state, services) = (machine.state().await?, machine.running().await?);
    assert_eq!((state.applied(), services.keys().map(String::as_str).collect::<Vec<_>>()), (None, vec!["rows", "rows-pgbouncer"]));
    let pending = state.pending().ok_or("the interrupted plan left no pending release")?;
    if !is_recorded {
        let [user, host, program, command] = ["1000", "laptop", "zirbana", "apply"].map(str::to_owned);
        let claim = machine.store().open(&literal!(Name, "production"), Scope::everything(), &Holder { user, host, program, command, started: Timestamp::now() }).await?;
        let created = "app:web/database:db".parse::<Address>()?;
        let forgotten = claim.update(|held| Ok::<_, StateFailure>(held.records.remove(&created))).await;
        claim.release().await?;
        assert!(forgotten?.is_some(), "the killed run had recorded its database");
    }

    let resumed = Report::read(&machine.replayed().await?)?;
    let completed = machine.state().await?;
    assert_eq!((resumed.release.as_ref(), completed.applied(), completed.pending()), (Some(pending), Some(pending), None), "the same plan completes the pending release");
    resumed.whole()?;
    let mut running = machine.running().await?;
    let replicas = ["app.web.serve.1", "app.web.serve.2"].map(|name| running.remove(name).is_some());
    let kept: String = sqlx::query_scalar("SELECT word FROM kept").fetch_one(&mut machine.postgres("web_db").await?).await?;
    assert_eq!((replicas, running, kept.as_str()), ([true; 2], services, "kept"), "each replica runs once beside the original services and rows");
    let (repeated, changed) = machine.changes(async { Report::read(&machine.replayed().await?) }).await?;
    assert_eq!((repeated.release.as_ref(), changed), (Some(pending), Vec::new()), "the finished plan repeats without a change");
    repeated.whole()
}

#[rstest]
#[case::a_replica_is_gone("app.web.serve.2", "app:web/process:serve", removed)]
#[case::a_running_namesake_took_the_place_of_the_pooler("rows-pgbouncer", "instance:rows/runtime", replaced)]
#[tokio::test]
async fn a_saved_plan_is_refused_by_what_changed_on_the_machine_and_a_new_review_restores_that_alone(
    #[case] unit: &str,
    #[case] address: &str,
    #[case] change: impl AsyncFn(&Machine, &str) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let machine = applied("saved-change").await?;
    change(&machine, &machine.project.container_name(unit)).await?;
    let mut changed = machine.running().await?;

    let (refused, touched) = machine.changes(machine.replayed()).await?;
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert_eq!((ExitCode::try_from(refused.status), reason.contains(address), touched), (Ok(ExitCode::DataErr), true, Vec::new()), "{reason}");

    machine.saved(&["plan", "production"]).await?;
    succeeded(machine.replayed().await?)?;
    let mut restored = machine.running().await?;
    let renewed = restored.remove(unit).ok_or_else(|| format!("nothing runs as {unit} again"))?;
    assert_ne!(Some(renewed), changed.remove(unit), "the engine's own container is back");
    assert_eq!(restored, changed, "every other container stays");
    Ok(())
}

#[tokio::test]
async fn a_saved_schema_change_is_refused_once_the_database_changed_and_a_new_review_shows_the_loss() -> Result<(), Box<dyn Error>> {
    const TABLE: &str = "create table posts (id int primary key, body text);\n";
    let machine = Machine::start("saved-schema").await?;
    define(&machine, &json!({ "structure": { "folder": "./sql", "allow": ["drop-column"] } }))?;
    let write = |sql: &str| {
        [&machine.author, &machine.runner].into_iter().try_for_each(|checkout| {
            fs_err::create_dir_all(checkout.path().join("sql"))?;
            fs_err::write(checkout.path().join("sql/posts.sql"), sql)
        })
    };
    let address = "app:web/database:db".parse::<Address>()?;
    let review = async || -> Result<_, Box<dyn Error>> {
        let Reviewed { changes } = read(machine.saved(&["plan", "--json", "production"]).await?.as_bytes())?;
        let change = changes.into_iter().filter(|change| change.address == address).exactly_one().map_err(|changes| format!("{} changes for {address}", changes.count()))?;
        let steps = change.observed.as_ref().and_then(|observed| observed.pointer("/schema/steps")).ok_or("the review shows no steps")?;
        Ok((<[Step; 1]>::deserialize(steps)?, change.data))
    };
    let add = "ALTER TABLE public.posts ADD COLUMN stars integer".to_owned();

    write(TABLE)?;
    machine.converge().await?;
    let mut database = machine.postgres("web_db").await?;
    sqlx::raw_sql("INSERT INTO posts VALUES (1, 'kept')").execute(&mut database).await?;
    write(&format!("{TABLE}alter table posts add column stars int;\n"))?;
    assert_eq!(review().await?, ([Step::Transaction(vec![add.clone()])], DataEffect::Retained));

    sqlx::raw_sql("ALTER TABLE posts ADD COLUMN likes int DEFAULT 7").execute(&mut database).await?;
    let refused = machine.replayed().await?;
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert_eq!((ExitCode::try_from(refused.status), reason.contains(&address.to_string())), (Ok(ExitCode::DataErr), true), "{reason}");
    assert_eq!(posts(&mut database).await?, json!([{ "id": 1, "body": "kept", "likes": 7 }]), "nobody reviewed the loss of the new column");

    assert_eq!(review().await?, ([Step::Transaction(vec!["ALTER TABLE public.posts DROP COLUMN likes".to_owned(), add])], DataEffect::Deleted));
    fs_err::write(machine.runner.path().join("sql/posts.sql"), format!("{TABLE}alter table posts add column later int;\n"))?;
    succeeded(machine.replayed().await?)?;
    assert_eq!(posts(&mut database).await?, json!([{ "id": 1, "body": "kept", "stars": null }]), "the plan brings the files that were reviewed");
    Ok(())
}

#[tokio::test]
async fn logs_read_every_replica_until_a_saved_removal_takes_the_workloads_and_leaves_their_data() -> Result<(), Box<dyn Error>> {
    let machine = applied("saved-removal").await?;
    let replica = |(name, id): (String, String)| Some(format!("machine:web/app:web/process:serve/replica:{} {}", name.strip_prefix("app.web.serve.")?, id.get(..12)?));
    let replicas = machine.running().await?.into_iter().filter_map(replica).collect::<BTreeSet<_>>();
    let printed = succeeded(machine.elsewhere(&["logs", "app:web", "production"]).output().await?)?;
    assert_eq!(printed.lines().map(str::to_owned).collect::<BTreeSet<_>>(), replicas, "each line names its replica, which prints its own container");

    let (_, changed) = machine.changes(machine.saved(&["destroy", "production", "--workloads"])).await?;
    assert_eq!(changed, Vec::<String>::new(), "a review removes nothing");
    succeeded(machine.replayed().await?)?;
    assert_eq!((machine.running().await?.len(), machine.volumes().await?), (0, BTreeSet::from([machine.project.container_name("rows")])));
    Ok(())
}
