use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use itertools::Itertools;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio::time::timeout;
use zirbana_deployment::development::Session;
use zirbana_deployment::host::Run;
use zirbana_deployment::ownership::{NAMESPACE, checkout};
use zirbana_docker::DockerError;
use zirbana_docker_tests::Object;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_registry::PinnedImage;

use crate::support::checkout::{Checkout, served};
use crate::support::endpoint::local_docker;
use crate::support::services::{LocalServices, decoded, recorded_port};
use crate::support::{BUSYBOX, home, own, own_home, own_project, session_on, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const MIGRATION: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table greeting (word text)""#;
const SEED: &str = r#"psql "$DATABASE_URL" -X --set=ON_ERROR_STOP=1 -c "insert into greeting values ('indigo')""#;

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn site(trial: &Checkout, page: &str) -> Result<Value, Box<dyn Error>> {
    own(&trial.docker, &[Object::Image(&format!("{NAMESPACE}/{}/*", trial.project))])?;
    let public = trial.root.path().join("public");
    fs_err::create_dir(&public)?;
    fs_err::write(public.join("index.html"), page)?;
    Command::new("git").args(["init", "--quiet"]).arg(trial.root.path()).status()?.exit_ok()?;
    Ok(json!({ "id": "app:site", "source": { "files": { "folder": "public" } } }))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ACCOUNTS]

#[tokio::test]
async fn up_runs_a_cached_image_without_access_to_the_supplier_account() -> Result<(), Box<dyn Error>> {
    let (mut trial, home) = (LocalServices::new("cached").await?, home()?);
    trial.host.home = home.path().to_owned();
    own_home(&trial.docker, &trial.host.home)?;
    let platform = trial.docker.daemon().await?.platform;
    let image = trial.docker.acquire(&PinnedImage::parse(BUSYBOX)?, Some(&platform)).await?;
    let document = decoded(&json!({
        "schema": env!("CARGO_PKG_VERSION"), "backend": trial.backend,
        "secrets": { "suppliers": { "sealedFile": { "file": "supplier.age", "identity": { "file": "absent.identity" } } } },
        "apps": [{ "id": "app:web", "source": { "image": { "reference": BUSYBOX } }, "processes": { "serve": { "entry": ["httpd", "-f"] } } }]
    }))?;
    let mut server = session_on(&trial.host.home, &trial.docker, true).await?;
    let started = Box::pin(Session::start(&Run::new("up", trial.host.started), &document, &trial.host)).await?;
    let launch = started.processes.iter().exactly_one().map_err(|_| started.to_string())?;
    let container = trial.docker.container(launch.id.as_deref().ok_or("no running process")?).await?.ok_or("no container")?;
    let running = container.image.ok_or("Docker omitted the image ID")?.parse()?;
    assert_matches!((running, container.state.and_then(|state| state.running)), (id, Some(true)) if image.has_digest(&id));
    drop(started);
    timeout(Duration::from_mins(1), server.wait()).await??.exit_ok()?;
    Ok(())
}

#[tokio::test]
async fn a_static_site_needs_no_application_account_for_telemetry_headers() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "static")?;
    let page = trial.backend.to_string();
    trial.define(&json!({
        "apps": [site(&trial, &page)?],
        "telemetry": { "endpoint": "http://collector.example:4318", "headers": { "authorization": "COLLECTOR_LOGIN" } },
        "secrets": { "application": { "sealedFile": { "file": "app.age", "identity": { "file": "absent.identity" } } } }
    }))?;
    let up = trial.up().await?;
    let served = reqwest::get(format!("http://{}/", up.address)).await?.error_for_status()?.text().await?;
    up.interrupted().await?;
    assert_eq!(served, page);
    Ok(())
}

// --- [SHARING]

#[tokio::test]
async fn exec_from_an_app_folder_reuses_the_database_of_an_up_at_the_project_root() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "up")?;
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
async fn a_first_session_serves_beside_a_container_that_outlasts_it() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "beside")?;
    trial.define(&json!({ "apps": [site(&trial, "served")?], "local": { "containers": [{ "id": "container:search", "image": BUSYBOX, "command": ["httpd", "-f"] }] } }))?;
    trial.up().await?.interrupted().await?;
    assert_eq!(trial.running().await?.into_keys().collect::<Vec<_>>(), ["search"], "what runs after the session");
    Ok(())
}

// --- [EDITS]

#[tokio::test]
async fn up_follows_each_edit_and_serves_the_last_version_that_starts() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "edits")?;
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
async fn changing_the_backend_during_up_leaves_the_other_checkout_untouched() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let trial = Checkout::new(&docker, "original")?;
    let renamed = unique("renamed").parse()?;
    let root = fs_err::canonicalize(trial.root.path())?;
    let other = checkout(&renamed, &root);
    own_project(&docker, &other.name)?;
    own(&docker, &[Object::Image(&format!("{NAMESPACE}/{other}/*"))])?;
    let backend = trial.backend.as_ref();
    let app = site(&trial, backend)?;
    let original = json!({ "apps": [app] });
    trial.define(&original)?;
    let mut up = trial.up().await?;
    let before = trial.running().await?;

    trial.define(&json!({ "backend": renamed, "apps": [app] }))?;
    up.printed(|line| (line.starts_with("failed ") || served(line).is_some()).then_some(())).await?;
    assert_eq!(docker.project_containers(&other).await?, []);
    assert_eq!(trial.running().await?, before);
    let page = reqwest::get(format!("http://{}/", up.address)).await?.error_for_status()?.text().await?;
    assert_eq!(page, backend);
    trial.define(&original)?;
    let restored = up.printed(served).await?;
    assert_eq!((restored, trial.running().await?), (up.address, before));
    up.interrupted().await
}
