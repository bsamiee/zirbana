use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::process::Command;

use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use zirbana_docker::DockerError;
use zirbana_docker_tests::Object;
use zirbana_placement::catalog::ServiceEngine;

use crate::support::checkout::{Checkout, served};
use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, own, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const MIGRATION: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table greeting as select 'indigo' as word" && psql "$ZIRBANA_DB_POOL_URL" -Xc "table greeting""#;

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
async fn up_serves_a_built_app_exec_reuses_its_database_and_an_interrupt_releases_the_session() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "up")?;
    own(&docker, &[Object::Image(&format!("zirbana/{}*/*", trial.backend))])?;
    let notes = json!({
        "id": "app:notes", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": {} } },
        "processes": { "migrate": { "entry": ["sh", "-c", MIGRATION], "run": "release" } }
    });
    trial.define(&json!({ "apps": [site(&trial, "served")?, notes] }))?;
    let held = async || Ok::<_, DockerError>(docker.project_containers(&trial.project).await?.into_iter().filter_map(|held| held.id).collect::<BTreeSet<_>>());

    let up = trial.up().await?;
    let address = up.address;
    let page = async || reqwest::get(format!("http://{address}/")).await?.error_for_status()?.text().await;
    assert_eq!(page().await?, "served", "the built site at {address}");
    let serving = held().await?;

    let printed = succeeded(trial.engine(&["exec", "app:notes", "--", "sh", "-c", r#"printf '%s\n' "$ZIRBANA_DB_URL" "$ZIRBANA_DB_POOL_URL""#])?.output().await?)?;
    let [direct, pooled] = <[&str; 2]>::try_from(printed.lines().collect::<Vec<_>>()).map_err(|lines| format!("two connection URLs wanted, found {lines:?}"))?;
    for url in [direct, pooled] {
        let word = sqlx::query_scalar::<_, String>("SELECT word FROM greeting").fetch_one(&mut PgConnection::connect(url).await?).await?;
        assert_eq!(word, "indigo", "what the release task wrote, read at {url}");
    }
    assert_eq!((held().await?, page().await?.as_str()), (serving, "served"), "the session goes on as before `exec`");

    up.interrupted().await?;
    let left = docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|failures| format!("{failures:?}"))?;
    let networks = left.networks.iter().filter(|network| trial.project.owns(network.labels.as_ref())).count();
    assert_eq!((left.containers.len(), networks, left.volumes.len()), (0, 0, 1), "containers, networks and the database's volume");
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
