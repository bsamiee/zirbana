use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use itertools::Itertools;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use zirbana_docker::DockerError;
use zirbana_docker_tests::Object;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::{POOLER_PORT, PORT};

use crate::support::checkout::{Checkout, served};
use crate::support::endpoint::local_docker;
use crate::support::services::recorded_port;
use crate::support::{BUSYBOX, own, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const MIGRATION: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table greeting (word text)""#;
const SEED: &str = r#"psql "$DATABASE_URL" -X --set=ON_ERROR_STOP=1 -c "insert into greeting values ('indigo')""#;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn site(trial: &Checkout, page: &str) -> Result<Value, Box<dyn Error>> {
    let public = trial.root.path().join("public");
    fs_err::create_dir(&public)?;
    fs_err::write(public.join("index.html"), page)?;
    Command::new("git").args(["init", "--quiet"]).arg(trial.root.path()).status()?.exit_ok()?;
    Ok(json!({ "id": "app:site", "source": { "files": { "folder": "public" } } }))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn exec_from_an_app_folder_reuses_the_database_of_an_up_at_the_project_root() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "up")?;
    own(&docker, &[Object::Image(&format!("zirbana/{}*/*", trial.backend))])?;
    let notes = json!({
        "id": "app:notes", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": {} } },
        "processes": {
            "migrate": { "entry": ["sh", "-c", MIGRATION], "run": "release" },
            "seed": { "entry": ["sh", "-c", SEED], "run": { "seed": "db" }, "env": { "DATABASE_URL": { "connectionField": { "key": "db", "field": "poolUrl" } } } }
        }
    });
    trial.define(&json!({ "apps": [site(&trial, "served")?, notes] }))?;
    let held = async || Ok::<_, DockerError>(docker.project_containers(&trial.project).await?.into_iter().filter_map(|container| container.id).collect::<BTreeSet<_>>());

    let up = trial.up().await?;
    let address = up.address;
    let page = async || reqwest::get(format!("http://{address}/")).await?.error_for_status()?.text().await;
    assert_eq!(page().await?, "served", "the built site at {address}");
    let serving = held().await?;
    let services = trial.state().await?.services;
    let server = services.instances.values().filter(|node| node.ports.contains_key(&PORT)).exactly_one().map_err(|servers| format!("expected one PostgreSQL server, found {}", servers.count()))?;

    let printed = succeeded(
        trial.engine(&["exec", "app:notes", "--", "sh", "-c", r#"pwd -P && printf '%s\n' "$ZIRBANA_DB_URL" "$ZIRBANA_DB_POOL_URL""#])?.current_dir(trial.root.path().join("public")).output().await?,
    )?;
    let [folder, direct, pooled] = printed.lines().collect_array().ok_or("exec must report its working directory and both database URLs")?;
    assert_eq!(Path::new(folder), fs_err::canonicalize(trial.root.path())?, "an image runs from the definition's directory");
    let (direct, pooled) = (direct.parse::<PgConnectOptions>()?, pooled.parse::<PgConnectOptions>()?);
    assert_eq!([direct.get_port(), pooled.get_port()], [recorded_port(server, PORT)?.get(), recorded_port(server, POOLER_PORT)?.get()], "exec uses both ports opened by up");
    let mut writer = PgConnection::connect_with(&direct).await?;
    let mut reader = PgConnection::connect_with(&pooled).await?;
    let original = sqlx::query_scalar::<_, String>("SELECT word FROM greeting").fetch_all(&mut writer).await?;
    sqlx::query("INSERT INTO greeting VALUES ('nested')").execute(&mut writer).await?;
    let shared = sqlx::query_scalar::<_, String>("SELECT word FROM greeting ORDER BY word").fetch_all(&mut reader).await?;
    assert_eq!(original, ["indigo"], "the seed inserted one row after the release task created the table");
    assert_eq!(shared, ["indigo", "nested"], "the pool sees the seed and the write through the direct connection");
    let (closed_writer, closed_reader) = tokio::join!(writer.close(), reader.close());
    closed_writer.and(closed_reader)?;
    assert_eq!((held().await?, page().await?.as_str()), (serving, "served"), "the session goes on as before `exec`");

    up.interrupted().await?;
    let left = docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    let networks = left.networks.iter().filter(|network| trial.project.owns(network.labels.as_ref())).count();
    assert_eq!((left.containers.len(), networks, left.volumes.len()), (0, 0, 1), "containers, networks and the database's volume");
    assert!(left.volumes.iter().all(|volume| trial.project.owns_volume(volume, None)), "the checkout owns the database volume between sessions");
    Ok(())
}

#[tokio::test]
async fn up_follows_each_edit_and_serves_the_last_version_that_starts() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "edits")?;
    own(&docker, &[Object::Image(&format!("zirbana/{}*/*", trial.backend))])?;
    let apps = json!({ "apps": [site(&trial, "first")?] });
    trial.define(&apps)?;
    let page = async |address| reqwest::get(format!("http://{address}/")).await?.error_for_status()?.text().await;
    let write = |text: &str| fs_err::write(trial.root.path().join("public/index.html"), text);
    let mut up = trial.up().await?;

    write("second")?;
    let second = up.printed(served).await?;
    assert_eq!(page(second).await?, "second");

    fs_err::write(trial.root.path().join("backend.ts"), "export default {")?;
    let refused = up.printed(|line| line.starts_with("failed ").then(|| line.to_owned())).await?;
    assert_eq!(page(second).await?, "second", "beside `{refused}`");

    write("third")?;
    trial.define(&apps)?;
    let third = up.printed(served).await?;
    assert_eq!(page(third).await?, "third");
    up.interrupted().await
}

#[tokio::test]
async fn a_first_session_serves_beside_a_container_that_outlasts_it() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "beside")?;
    own(&docker, &[Object::Image(&format!("zirbana/{}*/*", trial.backend))])?;
    trial.define(&json!({ "apps": [site(&trial, "served")?], "local": { "containers": [{ "id": "container:search", "image": BUSYBOX, "command": ["sleep", "600"] }] } }))?;
    trial.up().await?.interrupted().await?;
    assert_eq!(trial.running().await?.into_keys().collect::<Vec<_>>(), ["search"], "what runs after the session");
    Ok(())
}
