use core::fmt::Debug;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use bollard::query_parameters::{ListImagesOptions, ListNetworksOptions};
use serde_json::Value;
use sqlx::PgConnection;
use tokio::io::{Join, join};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};
use zirbana_accounts_tests::Outcome;
use zirbana_deployment::host::ownership::{NAMESPACE, home_identity};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_docker::Label;
use zirbana_docker::containers::names;
use zirbana_docker_tests::run_id;
use zirbana_fixtures::Engine;
use zirbana_leases::{Client, Lease, LeaseError};

use super::checkout::Checkout;
use super::endpoint::docker_host;
use super::{ENGINE, WITHIN};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOLDERS]

pub(crate) struct Holder {
    child: Child,
    client: Client<Join<ChildStdout, ChildStdin>>,
}

impl Holder {
    pub(crate) fn start(engine: &mut Command) -> Outcome<Self> {
        let mut child = engine.args(["internal", "hold"]).stdin(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
        let (output, input) = child.stdout.take().zip(child.stdin.take()).ok_or("the engine opened no streams")?;
        Ok(Self { child, client: Client::new(join(output, input)) })
    }

    pub(crate) async fn acquire(&mut self, request: &Value) -> Result<Lease<Value>, LeaseError> { self.client.acquire(request).await }

    pub(crate) async fn leave(mut self) -> Outcome {
        drop(self.client);
        Ok(self.child.wait().await?.exit_ok()?)
    }

    pub(crate) async fn killed(mut self) -> io::Result<()> { self.child.kill().await }
}

// --- [INVENTORIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Container,
    Folder,
    Image,
    Network,
    Volume,
}

impl Checkout {
    pub(crate) async fn objects(&self) -> Outcome<BTreeSet<(Kind, String)>> {
        let (docker, home, reaper) = (&self.docker, EngineHome::User(self.home.path()), format!("{NAMESPACE}.reaper."));
        let filtered = |key: &str, value: String| HashMap::from([(key.to_owned(), vec![value])]);
        let owned = filtered("label", format!("{}={}", NAMESPACE.key(Label::Home), home_identity(home)?));
        let built = filtered("reference", format!("{NAMESPACE}/{}.*/*", self.backend));
        let networks = docker.api().list_networks(Some(ListNetworksOptions { filters: Some(owned.clone()) }));
        let images = docker.api().list_images(Some(ListImagesOptions { filters: Some(built), ..ListImagesOptions::default() }));
        let (containers, networks, volumes, images) = tokio::join!(docker.containers(owned.clone()), networks, docker.volume_inventory(owned), images);
        let folders = zirbana_filesystem::existing(fs_err::read_dir(home.path(Location::Checkouts)))?;
        let folders =
            folders.into_iter().flatten().map(|entry| entry?.file_name().into_string().map_err(|name| io::Error::other(format!("`{}` is no text", name.display())))).collect::<io::Result<Vec<_>>>()?;
        let containers = containers?.iter().filter_map(|held| names(held).next()).filter(|name| !name.starts_with(&reaper)).map(str::to_owned).collect();
        let found = [
            (Kind::Container, containers),
            (Kind::Folder, folders.into_iter().filter(|folder| *folder != self.project.name).collect()),
            (Kind::Image, images?.into_iter().flat_map(|image| image.repo_tags).collect()),
            (Kind::Network, networks?.into_iter().filter_map(|held| held.name).collect()),
            (Kind::Volume, volumes?.0.into_iter().map(|held| held.name).collect::<Vec<_>>()),
        ];
        Ok(found.into_iter().flat_map(|(kind, names)| names.into_iter().map(move |name| (kind, name))).collect())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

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

pub(crate) async fn eventually<T>(visit: impl AsyncFnMut() -> Outcome<T>) -> Outcome<T> { eventually_within(WITHIN, visit).await }

pub(crate) async fn eventually_within<T>(limit: Duration, mut visit: impl AsyncFnMut() -> Outcome<T>) -> Outcome<T> {
    let deadline = Instant::now() + limit;
    loop {
        match timeout(limit + WITHIN, visit()).await.map_err(|_| "what the case waits for gives no answer")? {
            Err(_) if Instant::now() < deadline => sleep(Duration::from_millis(50)).await,
            ended => break ended,
        }
    }
}

pub(crate) async fn settles<T: Debug + PartialEq<Want>, Want: Debug>(mut observe: impl AsyncFnMut() -> Outcome<T>, expected: Want, subject: &str) -> Outcome {
    let visit = async || -> Outcome {
        let observed = observe().await?;
        (observed == expected).ok_or_else(|| format!("{subject}: {observed:?} in place of {expected:?}").into())
    };
    eventually(visit).await
}

#[cfg(target_os = "linux")]
pub(crate) async fn undisturbed<T>(visit: impl AsyncFn() -> Outcome, work: impl Future<Output = Outcome<T>>) -> Outcome<T> { visited_every(Duration::from_millis(200), visit, work).await }

pub(crate) async fn visited_every<T>(pause: Duration, visit: impl AsyncFn() -> Outcome, work: impl Future<Output = Outcome<T>>) -> Outcome<T> {
    let mut rounds = interval(pause);
    rounds.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let interrupted = async {
        loop {
            rounds.tick().await;
            if let Err(interruption) = visit().await {
                break interruption;
            }
        }
    };
    tokio::select! {
        biased;
        interruption = interrupted => Err(interruption),
        done = work => done,
    }
}

pub(crate) async fn tenants(observer: &mut PgConnection) -> Outcome<Vec<String>> {
    const HELD: &str = "SELECT 'database ' || datname FROM pg_database UNION ALL SELECT 'role ' || rolname FROM pg_roles ORDER BY 1";
    Ok(sqlx::query_scalar(HELD).fetch_all(observer).await?)
}
