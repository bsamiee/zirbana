use core::fmt::Debug;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use bollard::query_parameters::{ListImagesOptions, ListNetworksOptions};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use tokio::io::{Join, join};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{Instant, sleep, timeout};
use zirbana::names::Name;
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, DockerError, Label};
use zirbana_docker_tests::run_id;
use zirbana_fixtures::Engine;
use zirbana_leases::{Client, Lease, LeaseError};

use super::checkout::Checkout;
use super::endpoint::docker_host;
use super::{ENGINE, WITHIN};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOLDERS]

#[derive(Debug, Deserialize)]
pub(crate) struct Connections {
    resources: BTreeMap<String, BTreeMap<String, String>>,
}

impl Connections {
    pub(crate) fn url(&self, resource: &str) -> Outcome<&str> {
        let url = self.resources.get(resource).and_then(|properties| properties.get("URL"));
        url.map(String::as_str).ok_or_else(|| format!("no URL of `{resource}` in {self:?}").into())
    }
}

pub(crate) struct Holder {
    child: Child,
    client: Client<Join<ChildStdout, ChildStdin>>,
}

impl Holder {
    pub(crate) fn start(home: &Path, directory: &Path, endpoint: &str) -> Outcome<Self> {
        let mut command = Command::new(ENGINE);
        command.args(["internal", "hold"]).current_dir(directory).env("HOME", home).env("DOCKER_HOST", endpoint);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()?;
        let (output, input) = child.stdout.take().zip(child.stdin.take()).ok_or("the engine opened no streams")?;
        Ok(Self { child, client: Client::new(join(output, input)) })
    }

    pub(crate) async fn acquire(&mut self, request: &Value) -> Result<Lease<Connections>, LeaseError> { self.client.acquire(request).await }

    pub(crate) async fn leave(mut self) -> Outcome {
        drop(self.client);
        Ok(self.child.wait().await?.exit_ok()?)
    }

    pub(crate) async fn killed(mut self) -> io::Result<()> { self.child.kill().await }
}

// --- [INVENTORIES]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Inventory {
    pub(crate) containers: BTreeSet<String>,
    pub(crate) networks: BTreeSet<String>,
    pub(crate) volumes: BTreeSet<String>,
}

impl Inventory {
    pub(crate) async fn of_home(docker: &Docker, identity: &str) -> Result<Self, DockerError> { Self::matching(docker, "label", format!("{}={identity}", NAMESPACE.key(Label::Home))).await }

    pub(crate) async fn of_backend(docker: &Docker, backend: &Name) -> Result<Self, DockerError> { Self::matching(docker, "name", backend.to_string()).await }

    async fn matching(docker: &Docker, filter: &str, value: String) -> Result<Self, DockerError> {
        let (filters, reaper) = (HashMap::from([(filter.to_owned(), vec![value])]), format!("{NAMESPACE}.reaper."));
        let networks = docker.api().list_networks(Some(ListNetworksOptions { filters: Some(filters.clone()) }));
        let (containers, networks, volumes) = tokio::join!(docker.containers(filters.clone()), networks, docker.volume_inventory(filters));
        Ok(Self {
            containers: containers?.iter().filter_map(|held| names(held).next()).filter(|name| !name.starts_with(&reaper)).map(str::to_owned).collect(),
            networks: networks?.into_iter().filter_map(|held| held.name).collect(),
            volumes: volumes?.0.into_iter().map(|held| held.name).collect(),
        })
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn database(instance: &str) -> Value { json!({ "resources": [{ "key": "db", "request": { "postgres": {} } }], "instance": instance }) }

pub(crate) fn engine_at(home: &Path, directory: &Path) -> io::Result<Engine> {
    let environment = BTreeMap::from([("HOME".into(), home.into()), ("DOCKER_HOST".into(), docker_host()?.into())]);
    Ok(Engine { executable: ENGINE.into(), directory: directory.to_owned(), environment })
}

pub(crate) fn home_of_run() -> Outcome<PathBuf> {
    let run = run_id()?;
    let home = PathBuf::from(format!("/tmp/zirbana.{run:.8}"));
    fs_err::create_dir_all(&home)?;
    Ok(home)
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn until<T>(mut observe: impl AsyncFnMut() -> Outcome<T>, is_reached: impl Fn(&T) -> bool) -> Outcome<T> {
    let deadline = Instant::now() + WITHIN;
    loop {
        match timeout(2 * WITHIN, observe()).await.map_err(|_| "what the case waits for gives no answer")?? {
            observed if is_reached(&observed) || Instant::now() > deadline => break Ok(observed),
            _ => sleep(Duration::from_millis(50)).await,
        }
    }
}

pub(crate) async fn settles<T: Debug + PartialEq<Want>, Want: Debug>(observe: impl AsyncFnMut() -> Outcome<T>, expected: Want, subject: &str) -> Outcome {
    let observed = until(observe, |observed| *observed == expected).await?;
    (observed == expected).ok_or_else(move || format!("{subject}: {observed:?} in place of {expected:?}").into())
}

pub(crate) async fn artifacts(trial: &Checkout) -> Outcome<BTreeSet<String>> {
    let filters = Some(HashMap::from([("reference".to_owned(), vec![format!("{NAMESPACE}/{}.*/*", trial.backend)])]));
    let images = trial.docker.api().list_images(Some(ListImagesOptions { filters, ..ListImagesOptions::default() })).await?;
    let folders = zirbana_filesystem::existing(fs_err::read_dir(EngineHome::User(trial.home.path()).path(Location::Checkouts)))?;
    let folders = folders.into_iter().flatten().map(|entry| entry.map(|entry| entry.path())).collect::<io::Result<Vec<_>>>()?;
    let leased = folders.into_iter().filter(|folder| !folder.ends_with(&trial.project.name)).map(|folder| folder.display().to_string());
    Ok(images.into_iter().flat_map(|image| image.repo_tags).chain(leased).collect())
}

pub(crate) async fn tenants(observer: &mut PgConnection) -> Outcome<Vec<String>> {
    const HELD: &str = "SELECT 'database ' || datname FROM pg_database UNION ALL SELECT 'role ' || rolname FROM pg_roles ORDER BY 1";
    Ok(sqlx::query_scalar(HELD).fetch_all(observer).await?)
}
