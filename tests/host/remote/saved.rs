use core::error::Error;
use std::collections::BTreeSet;
use std::io;

use bollard::models::ContainerCreateBody;
use bollard::query_parameters::CreateContainerOptions;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use sysexits::ExitCode;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_provisioning::graph::{Change, DataEffect};

use crate::support::machine::{Machine, app};
use crate::support::{BUSYBOX, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Reviewed {
    changes: Vec<Change<Address, Value>>,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn define(machine: &Machine, database: &Value) -> io::Result<()> {
    let serve = json!({ "entry": ["sh", "-c", "hostname; exec httpd -f -p 8080"], "keep": { "ready": { "tcp": 8080 }, "stop": { "within": "1s" } } });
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

async fn posts(database: &mut PgConnection) -> Result<Vec<String>, sqlx::Error> { sqlx::query_scalar("SELECT to_jsonb(posts)::text FROM posts").fetch_all(database).await }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_saved_plan_applies_from_another_checkout_and_its_replay_changes_nothing() -> Result<(), Box<dyn Error>> {
    let machine = applied("saved-replay").await?;
    let (running, basis) = (machine.running().await?, machine.state().await?.basis()?);
    assert_eq!(running.keys().collect::<Vec<_>>(), ["app.web.serve.1", "app.web.serve.2", "rows", "rows-pgbouncer"]);

    let (_, changed) = machine.changes(async { succeeded(machine.replayed().await?) }).await?;
    assert_eq!((changed, machine.running().await?), (Vec::new(), running));
    assert_eq!(machine.state().await?.basis()?, basis, "the replay records no release of its own");
    Ok(())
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
    let review = async || -> Result<(BTreeSet<String>, DataEffect), Box<dyn Error>> {
        let Reviewed { changes } = read(machine.saved(&["plan", "--json", "production"]).await?.as_bytes())?;
        let change = changes.into_iter().find(|change| change.address.to_string() == "app:web/database:db").ok_or("the review leaves the database out")?;
        let statements = change.observed.as_ref().and_then(|observed| observed.pointer("/schema/statements")).ok_or("the review shows no statements")?;
        Ok((BTreeSet::deserialize(statements)?, change.data))
    };
    let add = "ALTER TABLE public.posts ADD COLUMN stars integer".to_owned();

    write(TABLE)?;
    machine.converge().await?;
    let mut database = machine.postgres("web_db").await?;
    sqlx::raw_sql("INSERT INTO posts VALUES (1, 'kept')").execute(&mut database).await?;
    write(&format!("{TABLE}alter table posts add column stars int;\n"))?;
    assert_eq!(review().await?, (BTreeSet::from([add.clone()]), DataEffect::Retained));

    sqlx::raw_sql("ALTER TABLE posts ADD COLUMN likes int DEFAULT 7").execute(&mut database).await?;
    let refused = machine.replayed().await?;
    let reason = String::from_utf8_lossy(&refused.stderr);
    assert_eq!((ExitCode::try_from(refused.status), reason.contains("app:web/database:db")), (Ok(ExitCode::DataErr), true), "{reason}");
    assert_eq!(posts(&mut database).await?, [r#"{"id": 1, "body": "kept", "likes": 7}"#], "nobody reviewed the loss of the new column");

    assert_eq!(review().await?, (BTreeSet::from([add, "ALTER TABLE public.posts DROP COLUMN likes".to_owned()]), DataEffect::Deleted));
    succeeded(machine.replayed().await?)?;
    assert_eq!(posts(&mut database).await?, [r#"{"id": 1, "body": "kept", "stars": null}"#]);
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
