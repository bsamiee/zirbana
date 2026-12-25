use core::error::Error;
use core::future::pending;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use itertools::Itertools;
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{ConnectOptions, PgConnection};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use tokio::task::JoinSet;
use zirbana::names::Name;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, project};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, Host, Label};
use zirbana_docker_tests::Object;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_state::Files;

use crate::support::endpoint::{docker_host, local_docker};
use crate::support::services::{recorded_port, secret};
use crate::support::{home, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const MACHINE: &str = "FROM public.ecr.aws/docker/library/debian:13.8-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends iproute2 openssh-server && mkdir -p /run/sshd /var/lib/docker
";
pub(super) const WITHIN: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINE]

pub(super) struct Machine {
    pub(super) writes: UnboundedReceiver<String>,
    pub(super) holding: watch::Sender<fn(&str) -> bool>,
    port: u16,
}

impl Machine {
    async fn start(docker: &Docker, container: &str, folder: &Path, [host, login]: [&PrivateKey; 2]) -> Result<(Self, impl Future<Output = io::Result<()>> + use<>), Box<dyn Error>> {
        let engine = match docker.host() {
            Host::Socket(path) => Ok(path.to_path_buf()),
            other => Err(format!("the staged machine needs a local Docker socket, found {other:?}")),
        }?;
        fs_err::write(folder.join("host_key"), host.to_openssh(LineEnding::LF)?)?;
        fs_err::write(folder.join("authorized_keys"), login.public_key().to_openssh()?)?;
        let socket = folder.join("docker.sock");
        let (api, ssh) = (UnixListener::bind(&socket)?, TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?);
        native(&["build", "--progress=plain", "--label", container, "--tag", container, "-"], MACHINE).await?;
        let keys = format!("--volume={}:/etc/release:ro", folder.display());
        let relay_socket = format!("--volume={}:/var/run/docker.sock", socket.display());
        native(&["run", "--detach", "--init", "--network=host", "--name", container, &keys, &relay_socket, container, "sleep", "infinity"], "").await?;
        let (seen, writes) = unbounded_channel();
        let (holding, held) = watch::channel::<fn(&str) -> bool>(|_| false);
        let (port, container, endpoint) = (ssh.local_addr()?.port(), container.to_owned(), docker_host()?);
        let serve = async move {
            let mut sessions = JoinSet::new();
            loop {
                tokio::select! {
                    incoming = api.accept() => sessions.spawn(relay(incoming?.0, engine.clone(), held.clone(), seen.clone())),
                    incoming = ssh.accept() => sessions.spawn(login_session(incoming?.0, container.clone(), endpoint.clone())),
                };
            }
        };
        Ok((Self { writes, holding, port }, serve))
    }

    async fn application_create(&mut self) -> Result<(), Box<dyn Error>> {
        while !creates_application(&self.writes.recv().await.ok_or("the machine's Docker relay ended")?) {}
        Ok(())
    }

    pub(super) fn written(&mut self) -> Vec<String> { iter::from_fn(|| self.writes.try_recv().ok()).collect() }
}

fn creates_application(request: &str) -> bool { request.starts_with("POST ") && request.contains("/containers/create?") && request.contains(".app.") }

async fn relay(client: UnixStream, engine: PathBuf, holding: watch::Receiver<fn(&str) -> bool>, seen: UnboundedSender<String>) -> io::Result<()> {
    let mut client = BufReader::new(client);
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if client.read_until(b'\n', &mut head).await? == 0 {
            return Ok(());
        }
    }
    head.truncate(head.len() - 2);
    let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
    let request = String::from_utf8_lossy(head.split(|&byte| byte == b'\r').next().unwrap_or_default()).into_owned();
    let observes = request.starts_with("GET ") || request.starts_with("HEAD ") || request.contains("/exec");
    let withheld = holding.borrow()(&request);
    let is_stream = text.contains("\r\nupgrade:") || request == "PRI * HTTP/2.0";
    if !observes {
        seen.send(request).map_err(io::Error::other)?;
    }
    if withheld {
        return pending().await;
    }
    let ending: &[u8] = if is_stream { b"\r\n" } else { b"Connection: close\r\n\r\n" };
    let mut engine = UnixStream::connect(engine).await?;
    engine.write_all(&[head.as_slice(), ending].concat()).await?;
    copy_bidirectional(&mut client, &mut engine).await.map(drop)
}

async fn login_session(mut client: TcpStream, container: String, endpoint: String) -> io::Result<()> {
    let mut daemon = Command::new("docker")
        .args(["exec", "--interactive", &container, "/usr/sbin/sshd", "-i", "-h", "/etc/release/host_key"])
        .args(["-o", "AuthorizedKeysFile=/etc/release/authorized_keys", "-o", "StrictModes=no", "-o", "UsePAM=no"])
        .env("DOCKER_HOST", endpoint)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let (output, input) = daemon.stdout.take().zip(daemon.stdin.take()).ok_or_else(|| io::Error::other("the SSH daemon opened no streams"))?;
    copy_bidirectional(&mut client, &mut tokio::io::join(output, input)).await.map(drop)
}

// --- [TRIAL]

pub(super) struct Trial {
    pub(super) docker: Docker,
    pub(super) machine: Machine,
    environment: Name,
    store: ClaimStore,
    pub(super) folder: TempDir,
    pub(super) author: TempDir,
    pub(super) runner: TempDir,
    key: String,
}

impl Trial {
    fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    pub(super) fn command(&self, checkout: &TempDir, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .env("HOME", self.path("home"))
            .env("DOCKER_HOST", format!("unix://{}", self.path("absent.sock").display()))
            .envs(["ZIRBANA_MACHINE_WEB_KEY", "ZIRBANA_MACHINE_EDGE_KEY"].map(|variable| (variable, &self.key)))
            .current_dir(checkout)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store.read(&self.environment).await?) }

    async fn database(&self, port: NonZero<u16>) -> Result<PgConnection, Box<dyn Error>> {
        let record = self.state().await?.services;
        let instance = record.instances.into_values().exactly_one().map_err(|held| format!("{} services recorded for one database", held.len()))?;
        let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(recorded_port(&instance, port)?.get()).username("postgres");
        Ok(options.password(secret(&instance, Generated::Password)?.expose_secret()).database("web_db").ssl_mode(PgSslMode::Disable).connect().await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn native(arguments: &[&str], input: &str) -> Result<(), Box<dyn Error>> {
    let mut child = Command::new("docker").args(arguments).env("DOCKER_HOST", docker_host()?).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()?;
    child.stdin.take().ok_or("Docker opened no stdin")?.write_all(input.as_bytes()).await?;
    succeeded(child.wait_with_output().await?).map(drop)
}

pub(super) fn succeeded(output: Output) -> Result<Vec<u8>, Box<dyn Error>> {
    let Output { status, stdout, stderr } = output;
    status.success().ok_or_else(|| format!("{status}\n{}\n{}", String::from_utf8_lossy(&stdout), String::from_utf8_lossy(&stderr)))?;
    Ok(stdout)
}

fn source() -> Value { json!({ "image": { "reference": ServiceEngine::Traefik.image().to_string() } }) }

pub(super) async fn prepared(
    case: &str,
    (apps, instances, registry): (Value, Value, Option<&Reference>),
    run: impl AsyncFnOnce(&mut Trial) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let (docker, folder) = (local_docker().await?, home()?);
    let (author, runner) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?);
    let (backend, environment) = (Name::try_new(unique(case))?, Name::try_new("production")?);
    let project = project(&backend, &environment);
    let machine_name = unique("release-machine");
    own(&docker, &[Object::Named(&machine_name), Object::Image(&machine_name), Object::Labelled(&NAMESPACE.key(Label::Project), &project.to_string())])?;
    ["home", "machine"].into_iter().try_for_each(|name| fs_err::create_dir(folder.path().join(name)))?;
    let [host, login] = [PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?, PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)?];
    let (machine, serve) = Machine::start(&docker, &machine_name, &folder.path().join("machine"), [&host, &login]).await?;
    let definition = json!({
        "schema": env!("CARGO_PKG_VERSION"),
        "backend": backend,
        "registry": registry.map(|repository| format!("{}/{}", repository.registry(), repository.repository())),
        "apps": apps,
        "environments": [{
            "id": format!("environment:{environment}"),
            "instances": instances,
            "machines": [{
                "id": "machine:web",
                "capacity": { "ssh": { "host": "127.0.0.1", "port": machine.port } },
                "connection": { "host": { "hostKey": host.public_key().to_openssh()? } }
            }],
            "place": [{ "workload": "app:web/process:serve", "on": "machine:web", "replicas": 2 }]
        }]
    });
    [&author, &runner].into_iter().try_for_each(|checkout| fs_err::write(checkout.path().join("backend.ts"), format!("export default {definition};\n")))?;
    let store = ClaimStore::new(Files::new(EngineHome::User(&folder.path().join("home")).path(Location::Directory(Directory::Store))), &backend, None);
    let key = login.to_openssh(LineEnding::LF)?.to_string();
    let mut trial = Trial { docker, machine, environment, store, folder, author, runner, key };
    tokio::select! {
        result = Box::pin(run(&mut trial)) => result,
        ended = serve => ended.map_err(Into::into),
    }
}

mod rollback;
