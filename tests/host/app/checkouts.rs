use core::error::Error;
use core::iter;
use core::time::Duration;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use bollard::models::{ContainerConfig, SystemInfo, VolumeListResponse};
use bollard::query_parameters::{CommitContainerOptions, RemoveImageOptions};
use itertools::Itertools;
use redis::{AsyncTypedCommands, Client, ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo};
use rustix::process::{Pid, Signal, kill_process};
use secrecy::ExposeSecret;
use sysexits::ExitCode;
use tempfile::TempDir;
use tiny_http::{Method, Server};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::LOCAL;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, checkout, labelled};
use zirbana_deployment::state::ClaimStore;
use zirbana_docker::containers::labels;
use zirbana_docker::{Docker, Label};
use zirbana_placement::catalog::Generated;
use zirbana_state::Files;

use super::fixture::{BASE, id, running};
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::services::credential;
use crate::support::{home, own_project, unique};

// --- [VALUES] --------------------------------------------------------------------------

const OWNER: &str = "portfolio_sessions:owner";

// --- [TYPES] ---------------------------------------------------------------------------

struct Trial {
    docker: Docker,
    backend: Name,
    daemon: PathBuf,
    alias: PathBuf,
    home: TempDir,
}

struct Checkout {
    folder: PathBuf,
    ids: [String; 2],
    volume: String,
    port: u16,
    client: Client,
}

// --- [FIXTURES] ------------------------------------------------------------------------

impl Checkout {
    fn move_aside(&self) -> io::Result<()> { fs_err::rename(&self.folder, self.folder.with_file_name("away")) }

    fn restore(&self) -> io::Result<()> { fs_err::rename(self.folder.with_file_name("away"), &self.folder) }

    fn cloned(&self, trial: &Trial) -> io::Result<PathBuf> {
        let folder = self.folder.with_file_name(unique("clone"));
        own_project(&trial.docker, &checkout(&trial.backend, &folder).name)?;
        fs_err::create_dir_all(&folder)?;
        fs_err::copy(self.folder.join("backend.ts"), folder.join("backend.ts"))?;
        Ok(folder)
    }

    async fn owner(&self) -> Result<Option<String>, redis::RedisError> { self.client.get_multiplexed_async_connection().await?.get(OWNER).await }
}

impl Trial {
    fn engine(&self, folder: &Path, command: &str, socket: &Path) -> Command {
        let mut engine = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        engine
            .arg(command)
            .current_dir(folder)
            .env("HOME", self.home.path())
            .env_remove("DOCKER_CONTEXT")
            .env("DOCKER_HOST", format!("unix://{}", socket.display()))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        engine
    }

    async fn run(&self, folder: &Path, command: &str, socket: &Path) -> Result<(ExitCode, String), Box<dyn Error>> {
        let output = timeout(Duration::from_mins(3), self.engine(folder, command, socket).output()).await??;
        let report = String::from_utf8(output.stderr)?;
        let status = ExitCode::try_from(output.status).map_err(|status| format!("{command} in {}: {status}\n{report}", folder.display()))?;
        Ok((status, report))
    }

    async fn prune(&self) -> Result<String, Box<dyn Error>> {
        let (status, report) = self.run(self.home.path(), "prune", &self.daemon).await?;
        assert_eq!(status, ExitCode::Ok, "{report}");
        Ok(report)
    }

    async fn prune_against(&self, info: &SystemInfo, volumes: &VolumeListResponse) -> Result<(ExitCode, String), Box<dyn Error>> {
        let (info, volumes) = (serde_json::to_string(info)?, serde_json::to_string(volumes)?);
        let peer = Arc::new(Server::http_unix(&self.alias).map_err(io::Error::other)?);
        let requests = Arc::clone(&peer);
        let answering = spawn_blocking(move || {
            requests.incoming_requests().try_for_each(|request| {
                let (status, body) = match (request.method(), request.url().split('?').next().and_then(|path| path.rsplit('/').next())) {
                    (Method::Get, Some("info")) => (200, info.as_str()),
                    (Method::Get, Some("volumes")) => (200, volumes.as_str()),
                    (Method::Get, Some("networks" | "json")) => (200, "[]"),
                    _ => (501, ""),
                };
                let mut answer = request.into_writer();
                write!(answer, "HTTP/1.1 {status} \r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len())?;
                answer.flush()
            })
        });
        let pruned = self.run(self.home.path(), "prune", &self.alias).await;
        peer.unblock();
        answering.await??;
        pruned
    }

    async fn apply(&self, folder: &Path, socket: &Path) -> Result<Checkout, Box<dyn Error>> {
        let (status, report) = self.run(folder, "apply", socket).await?;
        assert_eq!(status, ExitCode::Ok, "{report}");
        let project = checkout(&self.backend, folder);
        let store = EngineHome::User(self.home.path()).path(Location::Checkout { project: &project.name });
        let record = ClaimStore::new(Files::new(store), &self.backend, None).read(&literal!(Name, LOCAL)).await?.services;
        let (name, sessions) = record.instances.iter().exactly_one().map_err(|_| format!("session stores: {:?}", record.instances.keys()))?;
        let inspect = async |unit: &str| self.docker.api().inspect_container(&project.container_name(unit), None).await;
        let (service, search) = tokio::join!(inspect(name.as_ref()), inspect("search"));
        let (service, search) = (service?, search?);
        let volume = service.mounts.iter().flatten().find(|mount| mount.destination.as_deref() == Some("/data")).and_then(|mount| mount.name.clone()).ok_or("no volume at /data")?;
        let stored = self.docker.api().inspect_volume(&volume).await?;
        let owners = [labels(&service), labels(&search), Some(&stored.labels)].map(|labels| labelled(labels, Label::Folder));
        assert_eq!(owners, [folder.to_str(); 3], "owners of {}, search and {volume}", name.as_ref());

        let port = sessions.ports.values().exactly_one().map_err(|_| format!("session ports: {:?}", sessions.ports))?.get();
        let user = "portfolio_sessions";
        let login = RedisConnectionInfo::default().set_username(user).set_password(credential(sessions, user, Generated::Password)?.expose_secret());
        let client = Client::open(ConnectionAddr::Tcp("127.0.0.1".to_owned(), port).into_connection_info()?.set_redis_settings(login))?;
        Ok(Checkout { folder: folder.to_owned(), ids: [id(&service)?.to_owned(), id(&search)?.to_owned()], volume, port, client })
    }

    async fn workloads(&self, held: &Checkout) -> Result<[Option<bool>; 2], Box<dyn Error>> {
        let [service, search] = &held.ids;
        let (sessions, standalone) = tokio::join!(self.docker.container(service), self.docker.container(search));
        Ok([sessions?, standalone?].map(|container| container.map(|found| running(&found) == Some(true))))
    }

    async fn resume(&self, held: &Checkout) -> Result<Checkout, Box<dyn Error>> {
        held.restore()?;
        let restored = self.apply(&held.folder, &self.daemon).await?;
        assert_eq!((restored.port, &restored.volume), (held.port, &held.volume), "bindings for {}", held.folder.display());
        assert_eq!(held.owner().await?.as_deref(), held.folder.to_str(), "original login and data for {}", held.folder.display());
        Ok(restored)
    }
}

async fn trial(run_case: impl AsyncFnOnce(&Trial, [Checkout; 2]) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let home = home()?;
    let trial = Trial { docker: local_docker().await?, backend: literal!(Name, "docker"), daemon: docker_host()?.trim_start_matches("unix://").into(), alias: home.path().join("docker.sock"), home };
    let backend = &trial.backend;
    let definition = format!(
        r#"export default {{
            schema: "{}", backend: "{backend}",
            apps: [{{ id: "app:portfolio", source: {{ image: {{ reference: "{BASE}" }} }}, resources: {{ sessions: {{ kv: {{}} }} }}, processes: {{ web: {{ entry: ["sleep", "600"] }} }} }}],
            local: {{ containers: [{{ id: "container:search", image: "{BASE}", command: ["sh", "-c", "trap exit TERM; sleep 600 & wait"] }}] }}
        }};"#,
        env!("CARGO_PKG_VERSION")
    );
    let root = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?;
    let parent = fs_err::canonicalize(root.path())?;
    fs_err::os::unix::fs::symlink(&trial.daemon, &trial.alias)?;
    let shop = unique("shop");
    let folders = ["first", "second"].map(|path| parent.join(path).join(&shop));
    folders.iter().try_for_each(|folder| own_project(&trial.docker, &checkout(backend, folder).name))?;
    let start = async |folder: &Path| {
        fs_err::create_dir_all(folder)?;
        fs_err::write(folder.join("backend.ts"), &definition)?;
        let held = trial.apply(folder, &trial.alias).await?;
        held.client.get_multiplexed_async_connection().await?.set(OWNER, folder.as_os_str().as_encoded_bytes()).await?;
        Ok::<_, Box<dyn Error>>(held)
    };
    let [first, second] = &folders;
    let (one, two) = tokio::join!(start(first), start(second));
    let pair = [one?, two?];
    fs_err::remove_file(&trial.alias)?;
    run_case(&trial, pair).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn prune_keeps_ownership_until_the_original_engine_can_account_for_its_volumes() -> Result<(), Box<dyn Error>> {
    Box::pin(trial(async |trial, [live, missing]| {
        missing.move_aside()?;
        let original = trial.docker.api().info().await?;
        let empty = VolumeListResponse { volumes: Some(Vec::new()), warnings: None };
        let (refused, reason) = trial.prune_against(&SystemInfo { id: Some(unique("engine")), ..original.clone() }, &empty).await?;
        assert_eq!((refused, trial.workloads(&missing).await?), (ExitCode::DataErr, [Some(true); 2]), "another engine at the recorded socket: {reason}");

        let report = trial.prune().await?;
        assert_eq!(trial.workloads(&missing).await?, [None; 2], "the owner collects both workloads");
        assert_eq!(trial.workloads(&live).await?, [Some(true); 2], "the other checkout stays live");
        assert!(report.lines().any(|line| line.contains(&missing.volume) && line.contains(&missing.folder.display().to_string())), "{report}");

        let (partial, warning) = trial.prune_against(&original, &VolumeListResponse { warnings: Some(vec!["volume driver unavailable".to_owned()]), ..empty }).await?;
        assert_eq!(partial, ExitCode::Unavailable, "an incomplete list cannot release the retained volume: {warning}");
        trial.resume(&missing).await?;
        assert_eq!(live.owner().await?.as_deref(), live.folder.to_str(), "the other checkout keeps its data");
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn prune_skips_only_the_applying_checkout_and_reconsiders_it_after_release() -> Result<(), Box<dyn Error>> {
    Box::pin(trial(async |trial, mut pair| {
        let maintenance = fs_err::File::open(EngineHome::User(trial.home.path()).path(Location::MaintenanceLock))?;
        for _ in 0..pair.len() {
            let [busy, idle] = &pair;
            let peer = Server::http_unix(&trial.alias).map_err(io::Error::other)?;
            maintenance.lock()?;
            let mut apply = trial.engine(&busy.folder, "apply", &trial.alias).stdout(Stdio::null()).spawn()?;
            let _unanswered = peer.recv_timeout(Duration::from_mins(1))?.ok_or_else(|| format!("apply sent Docker no request: {:?}", apply.try_wait()))?;
            maintenance.unlock()?;
            busy.move_aside()?;
            idle.move_aside()?;
            trial.prune().await?;
            assert_eq!(trial.workloads(busy).await?, [Some(true); 2], "applying {}", busy.folder.display());
            assert_eq!(trial.workloads(idle).await?, [None; 2], "idle {}", idle.folder.display());
            assert_eq!(apply.try_wait()?, None, "apply for {}", busy.folder.display());
            apply.kill().await?;

            busy.restore()?;
            trial.prune().await?;
            assert_eq!(trial.workloads(busy).await?, [Some(true); 2], "returned {}", busy.folder.display());
            busy.move_aside()?;
            trial.prune().await?;
            assert_eq!(trial.workloads(busy).await?, [None; 2], "abandoned {}", busy.folder.display());

            let (next, previous) = tokio::join!(trial.resume(idle), trial.resume(busy));
            pair = [next?, previous?];
        }
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn prune_leaves_what_another_home_built_for_the_same_backend_on_the_same_engine() -> Result<(), Box<dyn Error>> {
    Box::pin(trial(async |trial, [mine, _]| {
        let home = home()?;
        let other = Trial { docker: trial.docker.clone(), backend: trial.backend.clone(), daemon: trial.daemon.clone(), alias: home.path().join("docker.sock"), home };
        let folder = mine.cloned(&other)?;
        let theirs = other.apply(&folder, &other.daemon).await?;
        let built = [&mine, &theirs].map(|held| format!("{NAMESPACE}/{}/portfolio:built", checkout(&trial.backend, &held.folder).name));
        for (held, image) in iter::zip([&mine, &theirs], &built) {
            let [_, container] = held.ids.clone();
            let (repo, tag) = image.split_once(':').ok_or("an image has a tag")?;
            let options = CommitContainerOptions { container: Some(container), repo: Some(repo.to_owned()), tag: Some(tag.to_owned()), ..CommitContainerOptions::default() };
            trial.docker.api().commit_container(options, ContainerConfig::default()).await?;
        }
        theirs.move_aside()?;
        other.prune().await?;
        let [kept, removed] = &built;
        let held = tokio::join!(trial.docker.image(kept, None), trial.docker.image(removed, None));
        assert_eq!((held.0?.is_some(), held.1?.is_some()), (true, false), "{kept} belongs to a checkout of another home, and the folder of {removed} is gone");
        trial.docker.api().remove_image(kept, None::<RemoveImageOptions>, None).await?;
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn a_first_session_serves_beside_a_container_that_outlasts_it() -> Result<(), Box<dyn Error>> {
    Box::pin(trial(async |trial, [mine, _]| {
        let folder = mine.cloned(trial)?;
        let project = checkout(&trial.backend, &folder);
        let mut up = trial.engine(&folder, "up", &trial.daemon).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let mut printed = BufReader::new(up.stdout.take().ok_or("up has no stdout")?).lines();
        let serving = async {
            while let Some(line) = printed.next_line().await? {
                if line.starts_with("app:portfolio/process:web") {
                    return Ok::<_, io::Error>(true);
                }
            }
            Ok(false)
        };
        let is_serving = timeout(Duration::from_mins(3), serving).await??;
        up.id().and_then(|id| Pid::from_raw(id.try_into().ok()?)).map(|id| kill_process(id, Signal::INT)).transpose()?;
        let ended = timeout(Duration::from_mins(1), up.wait_with_output()).await??;
        assert_eq!((is_serving, ended.status.code()), (true, Some(0)), "{}", String::from_utf8_lossy(&ended.stderr));
        let search = trial.docker.container(&project.container_name("search")).await?;
        assert_eq!(search.as_ref().map(running), Some(Some(true)), "the container that outlasts the session");
        Ok(())
    }))
    .await
}
