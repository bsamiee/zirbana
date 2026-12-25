use core::error::Error;
use core::future::pending;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use bollard::models::ContainerSummaryStateEnum::{EXITED, RUNNING};
use bollard::models::{ContainerCreateBody, ContainerSummaryStateEnum, EndpointSettings, ExecConfig, NetworkingConfig};
use bollard::query_parameters::CreateContainerOptions;
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{ConnectOptions, Connection, PgConnection};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::process::Command;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_build::{Artifact, Capture};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, WorkloadLabel, labelled, project, unit};
use zirbana_deployment::record::Instance;
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity, Snapshot};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::{Docker, Host, Label, Project};
use zirbana_docker_tests::Object;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_postgres::pgbouncer;
use zirbana_postgres::server::PORT;
use zirbana_registry::{AuthConfig, Client};
use zirbana_state::{Files, Holder, Scope, StateFailure};
use zirbana_state::records::Fingerprint;

use crate::database::server::{login, sqlstate};
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::registry::started;
use crate::support::services::{credential, recorded_port, secret};
use crate::support::{home, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const MACHINE: &str = "FROM public.ecr.aws/docker/library/debian:13.8-slim
RUN apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install --yes --no-install-recommends iproute2 openssh-server && mkdir -p /run/sshd /var/lib/docker
";
const ENTRY: [&str; 3] = ["sh", "-c", "echo serving; exec sleep infinity"];
pub(super) const WITHIN: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MACHINE]

pub(super) struct Machine {
    pub(super) writes: UnboundedReceiver<String>,
    pub(super) holding: watch::Sender<fn(&str) -> bool>,
    cutting: watch::Sender<fn(&str) -> bool>,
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
        let [(holding, held), (cutting, cut)] = [(); 2].map(|()| watch::channel::<fn(&str) -> bool>(|_| false));
        let (port, container, endpoint) = (ssh.local_addr()?.port(), container.to_owned(), docker_host()?);
        let serve = async move {
            let mut sessions = JoinSet::new();
            loop {
                tokio::select! {
                    incoming = api.accept() => sessions.spawn(relay(incoming?.0, engine.clone(), [held.clone(), cut.clone()], seen.clone())),
                    incoming = ssh.accept() => sessions.spawn(login_session(incoming?.0, container.clone(), endpoint.clone())),
                };
            }
        };
        Ok((Self { writes, holding, cutting, port }, serve))
    }

    async fn application_create(&mut self) -> Result<(), Box<dyn Error>> {
        while !creates_application(&self.writes.recv().await.ok_or("the machine's Docker relay ended")?) {}
        Ok(())
    }

    pub(super) fn written(&mut self) -> Vec<String> { iter::from_fn(|| self.writes.try_recv().ok()).collect() }
}

fn creates_application(request: &str) -> bool { request.starts_with("POST ") && request.contains("/containers/create?") && request.contains(".app.") }

async fn relay(client: UnixStream, engine: PathBuf, [holding, cutting]: [watch::Receiver<fn(&str) -> bool>; 2], seen: UnboundedSender<String>) -> io::Result<()> {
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
    let [withheld, is_cut] = [holding, cutting].map(|rule| rule.borrow()(&request));
    let is_stream = text.contains("\r\nupgrade:") || request == "PRI * HTTP/2.0";
    if !observes {
        seen.send(request).map_err(io::Error::other)?;
    }
    if is_cut {
        return Ok(());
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

#[derive(Deserialize)]
struct Report {
    release: DeploymentIdentity,
    machines: BTreeMap<String, Value>,
    failures: Vec<Value>,
}

#[derive(Debug, PartialEq, Eq)]
struct Workload {
    id: String,
    state: ContainerSummaryStateEnum,
    release: Option<String>,
    volumes: BTreeSet<String>,
}

struct Deployment {
    release: DeploymentIdentity,
    basis: Fingerprint,
    workloads: BTreeMap<String, Workload>,
    database: Name,
    cluster: i64,
}

#[derive(Debug, Clone, Copy)]
enum Change {
    Removed,
    Stopped,
    Replaced,
}

#[derive(Debug, Clone, Copy)]
enum Role {
    Replica(usize),
    Postgres,
    Pooler,
}

pub(super) struct Trial {
    pub(super) docker: Docker,
    pub(super) machine: Machine,
    project: Project,
    environment: Name,
    store: ClaimStore,
    pub(super) folder: TempDir,
    pub(super) author: TempDir,
    pub(super) runner: TempDir,
    key: String,
}

impl Trial {
    fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    fn plan_command(&self, checkout: &TempDir, arguments: &[&str]) -> Command {
        let mut command = self.command(checkout, arguments);
        command.arg(self.path("release.json"));
        command
    }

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

    async fn review(&self) -> Result<(), Box<dyn Error>> { succeeded(timeout(WITHIN, self.plan_command(&self.author, &["plan", self.environment.as_ref(), "--out"]).output()).await??).map(drop) }

    fn applying(&self, checkout: &TempDir) -> Command { self.plan_command(checkout, &["apply", "--json", "--plan"]) }

    async fn apply(&self, checkout: &TempDir) -> Result<Output, Box<dyn Error>> { Ok(timeout(WITHIN, self.applying(checkout).output()).await??) }

    async fn applied(&self, checkout: &TempDir) -> Result<(Report, Snapshot), Box<dyn Error>> {
        let report: Report = read(&succeeded(self.apply(checkout).await?)?)?;
        let state = self.state().await?;
        assert_eq!((report.failures.as_slice(), state.pending(), state.applied()), ([].as_slice(), None, Some(&report.release)), "apply of {} from {}", self.project, checkout.path().display());
        Ok((report, state))
    }

    async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store.read(&self.environment).await?) }

    fn name(&self, role: Role, database: &Name) -> Result<String, Box<dyn Error>> {
        Ok(match role {
            Role::Replica(number) => self.project.container_name(format_args!("app.web.serve.{number}")),
            Role::Postgres => self.project.container_name(database),
            Role::Pooler => unit(&self.project, database, Some(pgbouncer::NAME))?,
        })
    }

    async fn workloads(&self) -> Result<BTreeMap<String, Workload>, Box<dyn Error>> {
        self.docker
            .project_containers(&self.project)
            .await?
            .into_iter()
            .map(|container| {
                let name = container.names?.into_iter().next()?.trim_start_matches('/').to_owned();
                let release = labelled(container.labels.as_ref(), WorkloadLabel::Release).map(str::to_owned);
                let volumes = container.mounts.into_iter().flatten().filter_map(|mount| mount.name).collect();
                Some((name, Workload { id: container.id?, state: container.state?, release, volumes }))
            })
            .collect::<Option<_>>()
            .ok_or_else(|| "Docker omitted a container's name, ID or state".into())
    }

    async fn database(&self, port: NonZero<u16>) -> Result<PgConnection, Box<dyn Error>> {
        let record = self.state().await?.services;
        let instance = record.instances.into_values().exactly_one().map_err(|held| format!("{} services recorded for one database", held.len()))?;
        let options = PgConnectOptions::new_without_pgpass().host("127.0.0.1").port(recorded_port(&instance, port)?.get()).username("postgres");
        Ok(options.password(secret(&instance, Generated::Password)?.expose_secret()).database("web_db").ssl_mode(PgSslMode::Disable).connect().await?)
    }

    async fn shared(&self) -> Result<Instance, Box<dyn Error>> {
        let record = self.state().await?.services;
        Ok(record.instances.into_iter().find(|(name, _)| name.as_ref() == "rows").map(|(_, held)| held).ok_or("no shared server is recorded")?)
    }

    async fn administered(&self, database: &str) -> Result<PgConnection, Box<dyn Error>> {
        let server = self.shared().await?;
        Ok(login(recorded_port(&server, PORT)?, "postgres", secret(&server, Generated::Password)?, database).await?)
    }

    async fn shared_databases(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let mut server = self.administered("postgres").await?;
        Ok(sqlx::query_scalar("SELECT datname::text FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres'").fetch_all(&mut server).await?)
    }

    async fn insert(&self) -> Result<i64, Box<dyn Error>> {
        let mut database = self.database(PORT).await?;
        sqlx::raw_sql("SET ROLE web_db; CREATE TABLE sentinel (project text NOT NULL); RESET ROLE").execute(&mut database).await?;
        Ok(sqlx::query_scalar("INSERT INTO sentinel VALUES ($1) RETURNING (SELECT system_identifier FROM pg_control_system())").bind(&self.project.name).fetch_one(&mut database).await?)
    }

    async fn pooled_rows(&self) -> Result<Vec<(i64, String)>, Box<dyn Error>> {
        Ok(sqlx::query_as("SELECT system_identifier, project FROM pg_control_system() CROSS JOIN sentinel").fetch_all(&mut self.database(pgbouncer::PORT).await?).await?)
    }

    async fn completed(&mut self) -> Result<Deployment, Box<dyn Error>> {
        let (applied, state) = self.applied(&self.author).await?;
        let first = self.machine.written();
        assert!(first.iter().any(|write| creates_application(write)), "the relay must see the initial creates, got {first:?}");
        let database = assigned(&state)?;
        let workloads = self.workloads().await?;
        let expected = [Role::Replica(1), Role::Replica(2), Role::Postgres, Role::Pooler].into_iter().map(|role| self.name(role, database).map(|name| (name, RUNNING)));
        assert_eq!(states(&workloads), expected.collect::<Result<_, _>>()?, "initial deployment of {}", self.project);
        Ok(Deployment { release: applied.release, basis: state.basis()?, workloads, database: database.clone(), cluster: self.insert().await? })
    }

    async fn recreate(&self, name: &str) -> Result<String, Box<dyn Error>> {
        let api = self.docker.api();
        let held = api.inspect_container(name, None).await?;
        let config = held.config.ok_or("Docker omitted the container's configuration")?;
        let networks = held.network_settings.and_then(|settings| settings.networks).ok_or("Docker omitted the container's networks")?;
        let endpoints = networks.into_iter().map(|(network, endpoint)| (network, EndpointSettings { aliases: endpoint.aliases, ..EndpointSettings::default() })).collect();
        let body = ContainerCreateBody {
            image: config.image,
            entrypoint: Some(ENTRY.map(str::to_owned).into()),
            env: config.env,
            labels: config.labels,
            host_config: held.host_config,
            networking_config: Some(NetworkingConfig { endpoints_config: Some(endpoints) }),
            ..ContainerCreateBody::default()
        };
        self.docker.remove(name).await?;
        let created = api.create_container(Some(CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() }), body).await?;
        api.start_container(&created.id, None).await?;
        Ok(created.id)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn assigned(state: &Snapshot) -> Result<&Name, Box<dyn Error>> {
    let (database, machine) = state.volumes.iter().exactly_one().map_err(|held| format!("{} assignments for one volume", held.len()))?;
    assert_eq!(machine.as_ref(), "web", "machine holding {database}");
    Ok(database)
}

fn states(workloads: &BTreeMap<String, Workload>) -> BTreeMap<String, ContainerSummaryStateEnum> { workloads.iter().map(|(name, held)| (name.clone(), held.state)).collect() }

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

async fn staged(case: &str, run: impl AsyncFnOnce(&mut Trial) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    Box::pin(prepared(case, (json!([web()]), json!([]), None), async |trial| {
        trial.review().await?;
        run(trial).await
    }))
    .await
}

fn source() -> Value { json!({ "image": { "reference": ServiceEngine::Traefik.image().to_string() } }) }

fn web() -> Value { json!({ "id": "app:web", "source": source(), "resources": { "db": { "postgres": {} } }, "processes": { "serve": { "entry": ENTRY } } }) }

pub(super) async fn prepared(case: &str, (apps, instances, registry): (Value, Value, Option<&Reference>), run: impl AsyncFnOnce(&mut Trial) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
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
    let mut trial = Trial { docker, machine, project, environment, store, folder, author, runner, key };
    tokio::select! {
        result = Box::pin(run(&mut trial)) => result,
        ended = serve => ended.map_err(Into::into),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REPLAY]

#[tokio::test]
async fn a_completed_release_replays_from_another_checkout_without_touching_the_machine() -> Result<(), Box<dyn Error>> {
    staged("release-replay", async |trial| {
        let Deployment { release, basis, workloads, cluster, .. } = trial.completed().await?;
        let (replayed, state) = trial.applied(&trial.runner).await?;
        assert_eq!((replayed.release, replayed.machines), (release, BTreeMap::new()), "replay of {}", trial.project);
        assert_eq!((trial.machine.written(), trial.workloads().await?, state.basis()?), (Vec::new(), workloads, basis), "Docker writes, workloads and state on replay");
        assert_eq!(trial.pooled_rows().await?, [(cluster, trial.project.name.clone())], "original cluster and row through PgBouncer");
        Ok(())
    })
    .await
}

#[rstest]
#[case::replica_copied_under_a_new_id(Role::Replica(2), Change::Replaced)]
#[case::missing_replica(Role::Replica(2), Change::Removed)]
#[case::stopped_replica(Role::Replica(2), Change::Stopped)]
#[case::missing_postgres(Role::Postgres, Change::Removed)]
#[case::stopped_postgres(Role::Postgres, Change::Stopped)]
#[case::missing_pooler(Role::Pooler, Change::Removed)]
#[case::stopped_pooler(Role::Pooler, Change::Stopped)]
#[case::pooler_displaced_by_a_running_namesake(Role::Pooler, Change::Replaced)]
#[tokio::test]
async fn a_changed_workload_requires_a_new_review_before_recovery(#[case] role: Role, #[case] change: Change) -> Result<(), Box<dyn Error>> {
    staged("release-change", async |trial| {
        let Deployment { basis, mut workloads, database, cluster, .. } = trial.completed().await?;
        let serving = workloads.keys().cloned().collect::<BTreeSet<_>>();
        let name = trial.name(role, &database)?;
        let original = workloads.remove(&name).ok_or_else(|| format!("missing {name} before {change:?}"))?;
        let changed = match change {
            Change::Removed => {
                trial.docker.remove(&original.id).await?;
                None
            }
            Change::Stopped => {
                trial.docker.stop(&original.id).await?;
                Some(Workload { state: EXITED, ..original })
            }
            Change::Replaced => {
                let id = trial.recreate(&name).await?;
                assert_ne!(id, original.id, "replacement of {name}");
                Some(Workload { id, ..original })
            }
        };
        workloads.extend(changed.map(|held| (name.clone(), held)));
        assert_eq!(trial.workloads().await?, workloads, "only {name} changed before replay");

        let refused = trial.apply(&trial.runner).await?;
        assert_eq!(
            (ExitCode::try_from(refused.status), refused.stdout.len(), trial.machine.written()),
            (Ok(ExitCode::DataErr), 0, Vec::new()),
            "{change:?} {name}, {}",
            String::from_utf8_lossy(&refused.stderr)
        );
        assert_eq!((trial.workloads().await?, trial.state().await?.basis()?), (workloads, basis), "refusal preserved {change:?} {name}, its neighbors and the release");

        trial.review().await?;
        let (restored, _) = trial.applied(&trial.runner).await?;
        let running = trial.workloads().await?.into_iter().filter_map(|(unit, held)| (held.state == RUNNING).then_some(unit)).collect::<BTreeSet<_>>();
        assert_eq!(running, serving, "release {} after {change:?} {name}", restored.release.revision);
        assert_eq!(trial.pooled_rows().await?, [(cluster, trial.project.name.clone())], "cluster and row through PgBouncer after {change:?} {name}");
        Ok(())
    })
    .await
}

// --- [BUILDS]

#[rstest]
#[case::published_to_a_registry(true)]
#[case::captured_again_from_a_second_checkout(false)]
#[tokio::test]
async fn a_saved_build_deploys_from_another_runner(#[case] is_published: bool) -> Result<(), Box<dyn Error>> {
    let page = unique("page");
    let repository = if is_published { Some(started().await?) } else { None };
    let app = json!({ "id": "app:web", "source": { "files": { "folder": "public" } }, "processes": { "serve": {} } });
    Box::pin(prepared("release-build", (json!([app]), json!([]), repository.as_ref()), async |trial| {
        for checkout in iter::once(&trial.author).chain((!is_published).then_some(&trial.runner)) {
            Command::new("git").args(["init", "--quiet"]).arg(checkout.path()).status().await?.exit_ok()?;
            fs_err::create_dir(checkout.path().join("public"))?;
            fs_err::write(checkout.path().join("public/index.html"), &page)?;
        }
        trial.review().await?;
        let saved: Value = read(&fs_err::read(trial.path("release.json"))?)?;
        let changes = saved.pointer("/deployment/graph").and_then(Value::as_array).into_iter().flatten();
        let source = changes.filter(|change| change.get("address") == Some(&json!("app:web/artifacts"))).find_map(|change| change.pointer("/work/source"));
        let digest = source.and_then(Value::as_str).ok_or_else(|| format!("the saved plan names no capture: {saved}"))?.parse()?;
        let backend = saved.pointer("/deployment/backend").and_then(Value::as_str).unwrap_or_default();
        own(&trial.docker, &[Object::Image(&format!("{NAMESPACE}/{backend}/web"))])?;
        let (applied, _) = trial.applied(&trial.runner).await?;
        let workloads = trial.workloads().await?;
        let served = trial.docker.read_file(&trial.project.container_name("app.web.serve.1"), "/public/index.html", Limits { .. }).await?;
        assert_eq!((workloads.len(), served.as_deref()), (2, Some(page.as_bytes())), "replicas of the release and what one serves");
        let running = async |place: &Reference| -> Result<(), Box<dyn Error>> {
            own(&trial.docker, &[Object::Image(&format!("{}/{}", place.registry(), place.repository()))])?;
            let found = Capture::find(&Client::new(AuthConfig::default()), place, &digest).await?;
            let Some(Artifact::Image(image)) = found else { return Err(format!("{place} holds {found:?} for {digest}").into()) };
            let held = trial.docker.container(&trial.project.container_name("app.web.serve.2")).await?.and_then(|held| held.image);
            assert_eq!(held, Some(image.digest.to_string()), "the machine runs what {place} names");
            Ok(())
        };
        if let Some(repository) = &repository {
            running(repository).await?;
        }

        let apply = async || -> Result<Report, Box<dyn Error>> {
            let applying = trial.command(&trial.author, &["apply", trial.environment.as_ref(), "--json"]).output();
            Ok(read(&succeeded(timeout(WITHIN, applying).await??)?)?)
        };
        let again = apply().await?;
        assert_eq!((again.failures.as_slice(), &again.release, trial.workloads().await?), ([].as_slice(), &applied.release, workloads), "an ordinary apply of the same source keeps the release");
        let page_file = trial.author.path().join("public/index.html");
        let next = page.chars().rev().collect::<String>();
        fs_err::write(&page_file, &next)?;
        let changed = apply().await?;
        assert_eq!((changed.failures.as_slice(), changed.release == applied.release), ([].as_slice(), false), "a changed page takes a release of its own");
        let returned = timeout(WITHIN, trial.command(&trial.author, &["rollback", trial.environment.as_ref(), "--apply", "--json"]).output()).await??;
        let returned: Report = read(&succeeded(returned)?)?;
        let serving = trial.docker.read_file(&trial.project.container_name("app.web.serve.1"), "/public/index.html", Limits { .. }).await?;
        assert_eq!((returned.release.fingerprint, serving.as_deref()), (applied.release.fingerprint, Some(page.as_bytes())), "the rollback serves the first page from the image it kept");

        fs_err::write(&page_file, page.to_uppercase())?;
        assert_eq!(apply().await?.failures, Vec::<Value>::new());
        let held = trial.workloads().await?;
        let counted = [RUNNING, EXITED].map(|state| held.values().filter(|workload| workload.state == state).count());
        assert_eq!((counted, held.len()), ([2, 2], 4), "the machine holds the running release and the one it replaced alone");
        let earlier = changed.release.revision.id.to_string();
        let older = timeout(WITHIN, trial.command(&trial.author, &["rollback", trial.environment.as_ref(), "--to", &earlier, "--apply", "--json"]).output()).await??;
        let printed = String::from_utf8_lossy(&older.stdout);
        let named = printed.contains("app:web") && printed.contains("the definition names no `registry`");
        assert_eq!((older.status.success(), named), (is_published, !is_published), "{printed} {}", String::from_utf8_lossy(&older.stderr));
        let shown = trial.docker.read_file(&trial.project.container_name("app.web.serve.1"), "/public/index.html", Limits { .. }).await?;
        let want = if is_published { next } else { page.to_uppercase() };
        assert_eq!(
            (shown.as_deref(), is_published || trial.workloads().await? == held),
            (Some(want.as_bytes()), true),
            "an older release needs its image from the registry, and without one nothing changes"
        );
        fs_err::write(&page_file, &page)?;
        if let Some(repository) = &repository {
            let place = Reference::with_tag(repository.registry().to_owned(), format!("{}-moved", repository.repository()), String::new());
            let definition = trial.author.path().join("backend.ts");
            fs_err::write(&definition, fs_err::read_to_string(&definition)?.replace(repository.repository(), place.repository()))?;
            let moved = apply().await?;
            assert_eq!((moved.failures.as_slice(), moved.release == applied.release), ([].as_slice(), false), "another repository takes a release of its own");
            running(&place).await?;
        }
        Ok(())
    }))
    .await
}

// --- [ADDRESSES]

#[tokio::test]
async fn logs_read_every_replica_and_a_saved_removal_applies_from_another_checkout() -> Result<(), Box<dyn Error>> {
    staged("release-address", async |trial| {
        let Deployment { workloads, .. } = trial.completed().await?;
        let environment = trial.environment.as_ref();
        let printed = async |name: &str| -> Result<Vec<String>, Box<dyn Error>> {
            let printed = succeeded(timeout(WITHIN, trial.command(&trial.runner, &["logs", name, environment]).output()).await??)?;
            Ok(String::from_utf8(printed)?.lines().map(str::to_owned).sorted().collect())
        };
        let each = [1, 2].map(|replica| format!("machine:web/app:web/process:serve/replica:{replica} serving"));
        assert_eq!((printed("app:web").await?, printed("app:web/process:serve/replica:2").await?), (each.to_vec(), vec!["serving".to_owned()]), "logs of the app and of one replica");

        succeeded(timeout(WITHIN, trial.plan_command(&trial.author, &["destroy", environment, "--workloads", "--out"]).output()).await??)?;
        assert_eq!(trial.workloads().await?, workloads, "reviewing the removal changes nothing");
        let refused = timeout(WITHIN, trial.plan_command(&trial.runner, &["apply", "--parallel", "2", "--plan"]).output()).await??;
        assert_eq!((ExitCode::try_from(refused.status), trial.workloads().await?), (Ok(ExitCode::DataErr), workloads), "{}", String::from_utf8_lossy(&refused.stderr));
        succeeded(trial.apply(&trial.runner).await?)?;
        assert_eq!(states(&trial.workloads().await?), BTreeMap::new(), "the saved removal took every workload of {}", trial.project);
        Ok(())
    })
    .await
}

// --- [INTERRUPTION]

#[rstest]
#[case::recorded(true)]
#[case::not_yet_recorded(false)]
#[tokio::test]
async fn an_interrupted_release_resumes_from_another_checkout_on_the_database_it_created(#[case] is_recorded: bool) -> Result<(), Box<dyn Error>> {
    staged("release-resume", async |trial| {
        trial.machine.holding.send_replace(creates_application);
        let mut controller = trial.applying(&trial.author).spawn()?;
        tokio::select! {
            created = timeout(WITHIN, trial.machine.application_create()) => created??,
            ended = controller.wait() => return Err(format!("the controller ended before it created an application: {}", ended?).into()),
        }
        let cluster = trial.insert().await?;
        controller.kill().await?;
        trial.machine.holding.send_replace(|_| false);
        let state = trial.state().await?;
        let pending = state.pending().ok_or("the interrupted release is not pending")?;
        let database = assigned(&state)?;
        let services = trial.workloads().await?;
        let expected = [trial.name(Role::Postgres, database)?, trial.name(Role::Pooler, database)?].map(|name| (name, RUNNING));
        assert_eq!((state.applied(), states(&services)), (None, BTreeMap::from(expected)), "only PostgreSQL and PgBouncer run before resumption");
        if !is_recorded {
            let [user, host, program, command] = ["1000", "laptop", "zirbana", "apply"].map(str::to_owned);
            let claim = trial.store.open(&trial.environment, Scope::everything(), &Holder { user, host, program, command, started: Timestamp::now() }).await?;
            let created = "app:web/database:db".parse::<Address>()?;
            let forgotten = claim.update(|held| Ok::<_, StateFailure>(held.records.remove(&created))).await;
            claim.release().await?;
            assert!(forgotten?.is_some(), "the killed run had recorded its database");
        }

        let (resumed, _) = trial.applied(&trial.runner).await?;
        assert_eq!(&resumed.release, pending, "the same plan completes the pending release");
        let mut workloads = trial.workloads().await?;
        let replicas = [trial.name(Role::Replica(1), database)?, trial.name(Role::Replica(2), database)?].map(|name| workloads.remove(&name).map(|held| held.state));
        assert_eq!((replicas, workloads), ([Some(RUNNING); 2], services), "each replica runs once beside the original services");
        assert_eq!(trial.pooled_rows().await?, [(cluster, trial.project.name.clone())], "resumption kept the cluster and row through PgBouncer");
        trial.machine.written();
        let (repeated, _) = trial.applied(&trial.runner).await?;
        assert_eq!((&repeated.release, trial.machine.written()), (&resumed.release, Vec::new()), "the finished plan repeats without a change");
        Ok(())
    })
    .await
}

// --- [TASKS]

#[tokio::test]
async fn a_task_runs_once_for_its_release_and_a_seed_once_for_its_database() -> Result<(), Box<dyn Error>> {
    let app = |migration: &str| {
        let processes = json!({
            "serve": { "entry": ENTRY },
            "migrate": { "entry": ["sh", "-c", migration], "run": "release" },
            "fill": { "entry": ["sh", "-c", "exit 0"], "run": { "seed": "db" } }
        });
        json!({ "id": "app:web", "source": source(), "resources": { "db": { "postgres": {} } }, "processes": processes })
    };
    let (slow, quick, failing) = ("sleep 6", "exit 0", "echo refused; exit 3");
    Box::pin(prepared("release-task", (json!([app(slow)]), json!([]), None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let command = trial.command(&trial.author, &["apply", "--json", &environment]);
        let mut controller = { command }.spawn()?;
        let migration = trial.project.container_name("app.web.migrate");
        let running = async || trial.workloads().await.map(|held| held.iter().any(|(name, held)| name.starts_with(&migration) && held.state == RUNNING));
        timeout(WITHIN, async {
            while !running().await? {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Ok::<_, Box<dyn Error>>(())
        })
        .await??;
        controller.kill().await?;

        let released = async |held: &mut Trial| -> Result<(BTreeSet<String>, [usize; 2], String), Box<dyn Error>> {
            let applied = timeout(WITHIN, held.command(&held.author, &["apply", "--json", &environment]).output()).await??;
            let report: Partial = read(&applied.stdout)?;
            let writes = held.machine.written();
            let created = ["migrate", "fill"].map(|task| writes.iter().filter(|write| creates_application(write) && write.contains(&format!(".app.web.{task}"))).count());
            Ok((report.released, created, report.failures.join("\n")))
        };
        let web = BTreeSet::from(["web".to_owned()]);
        assert_eq!(released(trial).await?, (web.clone(), [1, 1], String::new()), "the killed run's migration finishes, and the seed runs on the new database");
        assert_eq!(released(trial).await?, (web.clone(), [0, 0], String::new()), "the same release runs neither again");

        let stated = |from: &str, to: &str| -> io::Result<()> { fs_err::write(&definition, fs_err::read_to_string(&definition)?.replace(from, to)) };
        stated(slow, quick)?;
        assert_eq!(released(trial).await?, (web.clone(), [1, 0], String::new()), "a new release migrates again, on the seeded database");
        let rollback = timeout(WITHIN, trial.command(&trial.author, &["rollback", &environment]).output()).await??;
        let printed = String::from_utf8_lossy(&rollback.stderr);
        assert_eq!((rollback.status.success(), printed.contains("app:web/process:migrate ran a task after that release")), (false, true), "{printed}");

        stated(quick, failing)?;
        let (refused, created, reason) = released(trial).await?;
        assert_eq!((refused, created, reason.contains("refused")), (BTreeSet::new(), [1, 0], true), "{reason}");
        let (repeated, again, kept) = released(trial).await?;
        assert_eq!((repeated, again, kept.contains("refused")), (BTreeSet::new(), [0, 0], true), "a failed migration keeps its result: {kept}");
        let serving = trial.workloads().await?;
        let replicas = [1, 2].map(|replica| serving.get(&trial.project.container_name(format_args!("app.web.serve.{replica}"))).map(|held| held.state));
        assert_eq!(replicas, [Some(RUNNING); 2], "the released version keeps serving");
        Ok(())
    }))
    .await
}

// --- [NEIGHBORS]

#[derive(Debug, Deserialize)]
struct Partial {
    released: BTreeSet<String>,
    withheld: BTreeMap<String, BTreeSet<String>>,
    failures: Vec<String>,
}

#[tokio::test]
async fn an_app_whose_schema_is_refused_leaves_its_neighbor_on_the_same_server_released() -> Result<(), Box<dyn Error>> {
    let blog = json!({
        "id": "app:blog",
        "source": source(),
        "resources": { "db": { "postgres": { "structure": "./sql" } } },
        "processes": { "serve": { "entry": ENTRY } }
    });
    let shared = json!([{ "service": "postgres", "id": "instance:shared", "serves": ["app:web", "app:blog"] }]);
    Box::pin(prepared("release-neighbor", (json!([blog, web()]), shared, None), async |trial| {
        let schema = trial.author.path().join("sql");
        fs_err::create_dir(&schema)?;
        fs_err::write(schema.join("posts.sql"), "create table posts (id missing_type);")?;
        let environment = trial.environment.to_string();
        let applying = async || -> Result<Partial, Box<dyn Error>> { Ok(read(&timeout(WITHIN, trial.command(&trial.author, &["apply", "--json", &environment]).output()).await??.stdout)?) };
        let first = applying().await?;
        assert_eq!(first.released, BTreeSet::from(["web".to_owned()]), "{first:?}");
        assert!(first.withheld.contains_key("app:blog/process:serve") && !first.withheld.contains_key("app:web/process:serve"), "{first:?}");
        assert!(first.failures.iter().any(|failure| failure.contains("app:blog/database:db")), "{first:?}");
        let web = [1, 2].map(|replica| trial.project.container_name(format_args!("app.web.serve.{replica}")));
        let serving = trial.workloads().await?;
        assert!(web.iter().all(|name| serving.get(name).is_some_and(|held| held.state == RUNNING)), "{serving:?}");

        fs_err::write(schema.join("posts.sql"), "create table posts (id int);")?;
        let second = applying().await?;
        assert_eq!((second.released, second.failures), (BTreeSet::from(["blog".to_owned(), "web".to_owned()]), Vec::new()));
        let kept = trial.workloads().await?;
        assert!(web.iter().all(|name| kept.get(name) == serving.get(name)), "the released neighbor keeps its containers");
        Ok(())
    }))
    .await
}

// --- [REVIEW]

#[tokio::test]
async fn a_review_shows_the_statements_of_a_schema_change_and_a_saved_one_is_refused_once_the_database_changed() -> Result<(), Box<dyn Error>> {
    let app = json!({ "id": "app:web", "source": source(), "resources": { "db": { "postgres": { "structure": "./sql" } } }, "processes": { "serve": { "entry": ENTRY } } });
    Box::pin(prepared("release-schema", (json!([app]), json!([]), None), async |trial| {
        const TABLE: &str = "create table posts (id int primary key, body text);\n";
        let environment = trial.environment.to_string();
        let write = |sql: &str| {
            [&trial.author, &trial.runner].into_iter().try_for_each(|checkout| {
                fs_err::create_dir_all(checkout.path().join("sql"))?;
                fs_err::write(checkout.path().join("sql/posts.sql"), sql)
            })
        };
        let planned = async |arguments: &[&str]| -> Result<Result<String, String>, Box<dyn Error>> {
            let printed = timeout(WITHIN, trial.command(&trial.author, &[&["plan", &environment], arguments].concat()).output()).await??;
            let text = String::from_utf8(printed.stdout)?;
            let change = text.split_inclusive('\n').skip_while(|line| !line.contains(" app:web/database:db, as ")).enumerate();
            let change = change.take_while(|(index, line)| *index == 0 || line.starts_with(' ')).map(|(_, line)| line).collect::<String>();
            Ok((!change.is_empty()).then_some(change).ok_or_else(|| format!("{text}{}", String::from_utf8_lossy(&printed.stderr))))
        };
        let saved = trial.path("release.json").display().to_string();
        let run = async |sql: &'static str| Ok::<_, Box<dyn Error>>(sqlx::raw_sql(sql).execute(&mut trial.database(PORT).await?).await.map(drop)?);

        write(TABLE)?;
        let first = planned(&[]).await?.map_err(|printed| format!("the first review lists the database: {printed}"))?;
        assert!(first.starts_with("create ") && first.contains("  schema:\n    first:\n      posts.sql\n  interruption: none, data: none"), "{first}");
        succeeded(timeout(WITHIN, trial.command(&trial.author, &["apply", &environment]).output()).await??)?;
        assert_eq!(planned(&[]).await?.ok(), None, "an applied folder needs no change");

        write(&format!("{TABLE}alter table posts add column stars int;\ncreate index by_body on posts (body);\n"))?;
        let changed = planned(&["--out", &saved]).await?.map_err(|printed| format!("the review lists the database: {printed}"))?;
        let statements = "    statements:\n      ALTER TABLE public.posts ADD COLUMN stars integer\n      CREATE INDEX CONCURRENTLY by_body ON public.posts USING btree (body)\n";
        assert!(changed.contains(statements) && changed.contains("      public.posts blocks reads and writes briefly\n") && changed.contains("interruption: queries, data: retained"), "{changed}");
        run("ALTER TABLE posts ADD COLUMN stars int").await?;
        let refused = trial.apply(&trial.runner).await?;
        let reason = String::from_utf8_lossy(&refused.stderr);
        assert_eq!((ExitCode::try_from(refused.status), reason.contains("app:web/database:db changed after the review")), (Ok(ExitCode::DataErr), true), "{reason}");
        trial.review().await?;
        succeeded(trial.apply(&trial.runner).await?)?;

        run("CREATE INDEX stray ON posts (stars)").await?;
        let drifted = planned(&[]).await?.map_err(|printed| format!("the review lists the changed database: {printed}"))?;
        assert!(drifted.contains("as schema changed outside the recorded requests") && drifted.contains("DROP INDEX CONCURRENTLY public.stray") && drifted.contains("interruption: none"), "{drifted}");
        let server = trial.workloads().await?.into_keys().find(|name| !name.contains(".app.") && !name.contains(pgbouncer::NAME)).ok_or("PostgreSQL runs")?;
        trial.docker.stop(&server).await?;
        let unread = planned(&[]).await?.map_err(|printed| format!("the review lists the unread database: {printed}"))?;
        assert!(unread.contains("  unresolved: its server does not run\n  interruption: unknown"), "{unread}");
        Ok(())
    }))
    .await
}

// --- [ROLLBACK]

#[tokio::test]
async fn a_rollback_returns_the_changed_app_alone_and_another_returns_it_forward() -> Result<(), Box<dyn Error>> {
    let app = |name: &str, word: &str| json!({ "id": format!("app:{name}"), "source": source(), "processes": { "serve": { "entry": ["sh", "-c", format!("echo {word}; exec sleep infinity")] } } });
    Box::pin(prepared("release-rollback", (json!([app("blog", "same"), app("web", "before")]), json!([]), None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let run = async |arguments: &[&str]| -> Result<Partial, Box<dyn Error>> {
            let output = timeout(WITHIN, trial.command(&trial.author, arguments).output()).await??;
            Ok(read(&succeeded(output)?)?)
        };
        let (names, both) =
            (["blog.serve.1", "web.serve.1", "web.serve.2"].map(|name| trial.project.container_name(format_args!("app.{name}"))), BTreeSet::from(["blog".to_owned(), "web".to_owned()]));
        let running = async || -> Result<[Option<(String, String)>; 3], Box<dyn Error>> {
            let mut held = Vec::new();
            for name in &names {
                let found = trial.docker.container(name).await?.filter(|found| found.state.as_ref().and_then(|state| state.running) == Some(true));
                held.push(found.and_then(|found| Some((found.id?, found.config?.entrypoint?.join(" ")))));
            }
            Ok(held.try_into().map_err(|held| format!("{held:?}"))?)
        };
        let words = |held: &[Option<(String, String)>; 3]| held.each_ref().map(|held| held.as_ref().and_then(|(_, entry)| ["same", "before", "after"].into_iter().find(|word| entry.contains(word))));
        let apply = ["apply", "--json", &environment];
        let back = ["rollback", "--apply", "--json", &environment];

        assert_eq!(run(&apply).await?.released, both);
        let first = running().await?;
        fs_err::write(&definition, fs_err::read_to_string(&definition)?.replace("before", "after"))?;
        assert_eq!(run(&apply).await?.released, both);
        let second = running().await?;
        assert_eq!((words(&first), words(&second), first.first() == second.first()), ([Some("same"), Some("before"), Some("before")], [Some("same"), Some("after"), Some("after")], true));

        let returned = run(&back).await?;
        let third = running().await?;
        assert_eq!((returned.failures, words(&third), third.first() == second.first()), (Vec::new(), words(&first), true), "the unchanged app keeps its container");
        let state = trial.state().await?;
        let releases = state.history().map(|committed| committed.release.fingerprint).collect::<Vec<_>>();
        assert_eq!((releases.len(), releases.first() == releases.last()), (3, true), "the rollback is a release of its own with the contents of the first");
        assert_eq!((run(&back).await?.failures, words(&running().await?)), (Vec::new(), words(&second)), "the next rollback returns the release it left");

        let earlier = state.history().last().and_then(|committed| committed.apps.values().last().map(ToString::to_string)).ok_or("the first release names no app")?;
        assert_eq!(
            (run(&["rollback", "--apply", "--json", "--to", &earlier, &environment]).await?.failures, words(&running().await?)),
            (Vec::new(), words(&first)),
            "one app returns by its own release"
        );

        let saved = trial.path("back.json").display().to_string();
        succeeded(timeout(WITHIN, trial.command(&trial.author, &["rollback", "--out", &saved, &environment]).output()).await??)?;
        let applying = ["apply", "--json", "--plan", &saved];
        assert_eq!((run(&applying).await?.failures, words(&running().await?)), (Vec::new(), words(&second)), "a saved rollback returns the release before the current one");
        let fourth = running().await?;
        assert_eq!((run(&applying).await?.failures, running().await?), (Vec::new(), fourth), "a finished rollback repeats without a change");
        Ok(())
    }))
    .await
}

// --- [RENAMES]

#[rstest]
#[case::with_its_request("rename-request", json!([]), "main")]
#[case::with_its_server("rename-server", json!([{ "service": "postgres", "id": "instance:shared", "serves": ["app:web"] }]), "db")]
#[tokio::test]
async fn a_rename_keeps_the_database_the_routes_and_the_releases_of_an_app(#[case] case: &str, #[case] instances: Value, #[case] key: &str) -> Result<(), Box<dyn Error>> {
    let answering = |word: &str| format!("while true; do printf 'HTTP/1.1 200 OK\\r\\nContent-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{word}' | nc -l -p 8080; done", word.len());
    let app = json!({ "id": "app:web", "source": source(), "resources": { "db": { "postgres": {} } }, "processes": { "serve": { "entry": ["sh", "-c", answering("first")], "port": 8080 } } });
    Box::pin(prepared(case, (json!([app]), instances, None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let stated = |changes: &[(&str, &str)]| -> io::Result<()> {
            let text = fs_err::read_to_string(&definition)?;
            fs_err::write(&definition, changes.iter().fold(text, |text, (from, to)| text.replace(from, to)))
        };
        let routes = r#""zone":{"cloudflare.zone":{"id":"zone:example.org"}},"ingress":{"machine":"machine:web"},"routes":[{"target":"app:web/process:serve","visibility":"private"}]"#;
        stated(&[(r#""id":"environment:production""#, &format!(r#""id":"environment:production",{routes}"#))])?;
        let proxy = format!("zirbana.{}.ingress.proxy", trial.project);
        let served = async || -> Option<String> {
            let command = ["wget", "-qO-", "--header", "Host: example.org", "http://127.0.0.1:8081/"].map(str::to_owned);
            let answer = trial.docker.output(&proxy, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await;
            answer.ok().map(|body| String::from_utf8_lossy(&body).into_owned())
        };
        let run = async |arguments: &[&str]| -> Result<Vec<u8>, Box<dyn Error>> { succeeded(timeout(WITHIN, trial.command(&trial.author, arguments).output()).await??) };
        let apply = ["apply", "--json", &environment];
        let running = async || -> Result<BTreeMap<String, String>, Box<dyn Error>> {
            Ok(trial.workloads().await?.into_iter().filter(|(_, held)| held.state == RUNNING).map(|(unit, held)| (unit, held.id)).collect())
        };
        let services = |held: &BTreeMap<String, String>| held.iter().filter(|(unit, _)| !unit.contains(".app.")).map(|(_, id)| id.clone()).collect::<BTreeSet<_>>();

        assert_eq!(read::<Partial>(&run(&apply).await?)?.failures, Vec::<String>::new());
        let (cluster, first) = (trial.insert().await?, running().await?);
        let request = if key == "db" { "" } else { r#""aliases":["app:web/database:db"]"# };
        stated(&[
            (r#""id":"app:web""#, r#""id":"app:shop","aliases":["app:web"]"#),
            (r#""db":{"postgres":{}}"#, &format!(r#""{key}":{{"postgres":{{{request}}}}}"#)),
            (r#""id":"machine:web""#, r#""id":"machine:edge","aliases":["machine:web"]"#),
            (r#""id":"instance:shared""#, r#""id":"instance:main","aliases":["instance:shared"]"#),
            (r#""serves":["app:web"]"#, r#""serves":["app:shop"]"#),
            (r#""target":"app:web"#, r#""target":"app:shop"#),
            (r#""workload":"app:web"#, r#""workload":"app:shop"#),
            (r#""on":"machine:web""#, r#""on":"machine:edge""#),
            (r#""machine":"machine:web""#, r#""machine":"machine:edge""#),
            ("first", "other"),
        ])?;
        let plan = String::from_utf8(run(&["plan", &environment]).await?)?;
        assert!(["rename app:web to app:shop", "rename machine:web to machine:edge"].into_iter().all(|line| plan.contains(line)), "{plan}");
        assert_eq!(read::<Partial>(&run(&apply).await?)?.failures, Vec::<String>::new());
        let (second, state) = (running().await?, trial.state().await?);
        assert_eq!((services(&second), served().await.as_deref()), (services(&first), Some("other")), "the server and the proxy run on, and the route leads to the renamed app");
        assert_eq!(trial.pooled_rows().await?, [(cluster, trial.project.name.clone())]);
        assert!(second.keys().all(|unit| !unit.contains(".app.web.")), "{second:?}");
        let left = state.records.keys().filter(|address| ["app:web", "machine:web", "instance:shared"].iter().any(|former| address.to_string().starts_with(former)));
        assert_eq!(left.collect::<Vec<_>>(), Vec::<&zirbana::reference::Address>::new());

        let again = String::from_utf8(run(&["plan", &environment]).await?)?;
        assert!(again.contains("nothing to change") && !again.contains("rename "), "{again}");
        assert_eq!((read::<Partial>(&run(&apply).await?)?.failures, running().await?), (Vec::new(), second.clone()), "a second apply changes nothing");
        let aliases = [r#","aliases":["app:web"]"#, r#","aliases":["machine:web"]"#, r#","aliases":["instance:shared"]"#, r#""aliases":["app:web/database:db"]"#];
        stated(&aliases.map(|text| (text, "")))?;
        assert_eq!((read::<Partial>(&run(&apply).await?)?.failures, running().await?), (Vec::new(), second), "nothing changes once the aliases are gone");

        let returned = run(&["rollback", "--apply", "--json", &environment]).await;
        let word = match returned {
            Ok(report) => {
                assert_eq!(read::<Partial>(&report)?.failures, Vec::<String>::new(), "a rollback finishes or is refused");
                "first"
            }
            Err(refused) if refused.to_string().contains("app:shop/database:db was renamed or removed after that release") => "other",
            Err(refused) => return Err(refused),
        };
        let expected = if key == "db" { "first" } else { "other" };
        assert_eq!(
            (word, served().await.as_deref(), services(&running().await?)),
            (expected, Some(expected), services(&first)),
            "a release from before the rename returns with its database, or not at all"
        );
        Ok(())
    }))
    .await
}

// --- [DISPOSAL]

#[rstest]
#[case::on_servers_of_its_own("dispose-alone", json!([]), false)]
#[case::on_shared_servers(
    "dispose-shared",
    json!([
        { "service": "postgres", "id": "instance:rows", "serves": ["app:web", "app:blog"] },
        { "service": "bucket", "id": "instance:files", "serves": ["app:web", "app:blog"] },
        { "service": "kv", "id": "instance:keys", "serves": ["app:web", "app:blog"] }
    ]),
    true
)]
#[tokio::test]
async fn data_outlasts_its_app_until_a_removal_names_it_and_protection_is_gone(#[case] case: &str, #[case] instances: Value, #[case] is_shared: bool) -> Result<(), Box<dyn Error>> {
    let resources = json!({ "db": { "postgres": { "protect": true } }, "files": { "bucket": {} }, "keys": { "kv": {} } });
    let app = |name: &str, held: Value| json!({ "id": format!("app:{name}"), "source": source(), "resources": held, "processes": { "serve": { "entry": ENTRY } } });
    let blog = app("blog", if is_shared { json!({ "db": { "postgres": {} }, "files": { "bucket": {} }, "keys": { "kv": {} } }) } else { json!({}) });
    let web = app("web", resources);
    Box::pin(prepared(case, (json!([web.clone(), blog]), instances, None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let declared = fs_err::read_to_string(&definition)?;
        let (stated, placed) = (format!("{web},"), r#""place":[{"on":"machine:web","replicas":2,"workload":"app:web/process:serve"}]"#);
        let gone = declared.replace(&stated, "").replace(r#""app:web","#, "").replace(placed, r#""place":[]"#);
        assert!(!gone.contains("app:web"), "{gone}");
        let run = async |arguments: &[&str]| -> Result<String, Box<dyn Error>> { Ok(String::from_utf8(succeeded(timeout(WITHIN, trial.command(&trial.author, arguments).output()).await??)?)?) };
        let apply = async |text: &str| -> Result<(), Box<dyn Error>> {
            fs_err::write(&definition, text)?;
            assert_eq!(read::<Partial>(run(&["apply", "--json", &environment]).await?.as_bytes())?.failures, Vec::<String>::new());
            Ok(())
        };
        let servers = async || -> Result<BTreeSet<String>, Box<dyn Error>> {
            Ok(trial.workloads().await?.into_iter().filter(|(name, held)| held.state == RUNNING && !name.contains(".app.")).map(|(name, _)| name).collect())
        };
        let volumes = async || -> Result<BTreeSet<String>, Box<dyn Error>> {
            Ok(trial.docker.observe_project(&trial.project, NonZero::<usize>::MIN).await.map_err(|failed| format!("{failed:?}"))?.volumes.into_iter().map(|volume| volume.name).collect())
        };
        let requests = ["app:web/bucket:files", "app:web/database:db", "app:web/kv:keys"];
        let recorded = async || -> Result<BTreeSet<String>, Box<dyn Error>> {
            Ok(trial.state().await?.records.iter().filter(|(_, record)| !record.is_vacant()).map(|(address, _)| address.to_string()).filter(|address| address.starts_with("app:web/")).collect())
        };
        let destroy = async |data: &[&str]| run(&[&["destroy", &environment, "--apply"][..], &data.iter().flat_map(|name| ["--delete", *name]).collect::<Vec<_>>()].concat()).await;

        apply(&declared).await?;
        let (first, held) = (servers().await?, volumes().await?);
        apply(&gone).await?;
        let plan = run(&["plan", &environment]).await?;
        assert!(plan.contains("app:web/database:db stays, as app:web/database:db is protected"), "{plan}");
        assert!(plan.contains("app:web/bucket:files stays with its data until `destroy --delete` names it"), "{plan}");
        let kept = servers().await?;
        assert!(kept.iter().any(|name| name.ends_with(if is_shared { ".rows" } else { "-app-web-db" })), "the server of the protected database runs on: {kept:?}");
        assert_eq!((volumes().await?, recorded().await?), (held.clone(), requests.map(str::to_owned).into()));
        let refused = destroy(&["app:web/database:db"]).await.err().map_or_default(|error| error.to_string());
        assert!(refused.contains("only retained data can be selected"), "{refused}");
        assert!(destroy(&[]).await?.contains("app:web/database:db is protected"), "a removal names what protection keeps");

        apply(&declared.replace(r#""protect":true"#, r#""protect":false"#)).await?;
        assert_eq!(servers().await?, first, "the app finds its servers and their data again");
        apply(&gone).await?;
        assert_eq!(volumes().await?, held);
        let removed = destroy(&requests).await?;
        assert!(requests.iter().all(|address| removed.contains(&format!("removed {address}"))), "{removed}");
        assert_eq!((recorded().await?, volumes().await?.len()), (BTreeSet::new(), if is_shared { held.len() } else { 0 }));
        if is_shared {
            let mut rows = trial.shared_databases().await?;
            rows.sort_unstable();
            assert_eq!(rows, ["blog_db"], "the neighbor keeps its database");
        }
        apply(&gone).await
    }))
    .await
}

#[tokio::test]
async fn an_app_reads_then_adopts_a_database_made_elsewhere() -> Result<(), Box<dyn Error>> {
    let app = |name: &str| json!({ "id": format!("app:{name}"), "source": source(), "resources": { "db": { "postgres": {} } }, "processes": { "serve": { "entry": ENTRY } } });
    let instances = json!([{ "service": "postgres", "id": "instance:rows", "serves": ["app:web", "app:blog"] }]);
    Box::pin(prepared("adopt-database", (json!([app("web"), app("blog")]), instances, None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let declared = fs_err::read_to_string(&definition)?;
        let overridden = |origin: &str| declared.replace(r#""place":["#, &format!(r#""overrides":[{{"app":"app:web","resources":{{"db":{{"{origin}":"ledger"}}}}}}],"place":["#));
        let apply = async |text: &str, apps: &[&str]| -> Result<(), Box<dyn Error>> {
            fs_err::write(&definition, text)?;
            succeeded(timeout(WITHIN, trial.command(&trial.author, &[&["apply", "--json", &environment][..], apps].concat()).output()).await??).map(drop)
        };
        let owners = async || -> Result<(String, bool, Vec<String>), Box<dyn Error>> {
            let mut ledger = trial.administered("ledger").await?;
            let database = "SELECT pg_get_userbyid(datdba)::text, shobj_description(oid, 'pg_database') IS NOT NULL FROM pg_database WHERE datname = 'ledger'";
            let (owner, is_marked) = sqlx::query_as(database).fetch_one(&mut ledger).await?;
            Ok((owner, is_marked, sqlx::query_scalar("SELECT tableowner::text FROM pg_tables WHERE schemaname = 'public' ORDER BY tablename").fetch_all(&mut ledger).await?))
        };
        let reached = async |role: &str| -> Result<PgConnection, Box<dyn Error>> {
            let server = trial.shared().await?;
            Ok(login(recorded_port(&server, PORT)?, role, credential(&server, role, Generated::Password)?, "ledger").await?)
        };

        apply(&declared, &["app:blog"]).await?;
        sqlx::raw_sql("CREATE ROLE ledger LOGIN PASSWORD 'before'").execute(&mut trial.administered("postgres").await?).await?;
        sqlx::raw_sql("CREATE DATABASE ledger OWNER ledger").execute(&mut trial.administered("postgres").await?).await?;
        let made = "CREATE TABLE entry (n int); INSERT INTO entry VALUES (1); CREATE TYPE unit AS ENUM ('one'); CREATE TABLE kept (n int); ALTER TABLE kept OWNER TO ledger";
        sqlx::raw_sql(made).execute(&mut trial.administered("ledger").await?).await?;

        apply(&overridden("existing"), &[]).await?;
        let mut reader = reached("web_db").await?;
        sqlx::query("INSERT INTO entry VALUES (2)").execute(&mut reader).await?;
        assert_eq!(sqlstate(sqlx::query("CREATE TABLE mine (n int)").execute(&mut reader).await)?.as_deref(), Some("42501"), "`existing` gives the app the rows and nothing to define");
        reader.close().await?;
        assert_eq!(owners().await?, ("ledger".to_owned(), false, vec!["postgres".to_owned(), "ledger".to_owned()]), "`existing` leaves the database to its owner");

        let warns = async || -> Result<bool, Box<dyn Error>> {
            let plan = succeeded(timeout(WITHIN, trial.command(&trial.author, &["plan", &environment]).output()).await??)?;
            Ok(String::from_utf8(plan)?.contains("its adoption gives login `ledger` a new password"))
        };
        fs_err::write(&definition, overridden("adopt"))?;
        assert!(warns().await?, "the plan says that adoption changes the password of the login");
        apply(&overridden("adopt"), &[]).await?;
        assert!(!warns().await?, "the adopted login keeps its password from then on");
        let mut writer = reached("ledger").await?;
        let rows = sqlx::query_scalar::<_, i32>("SELECT n FROM entry ORDER BY n").fetch_all(&mut writer).await?;
        sqlx::query("ALTER TABLE entry ADD COLUMN at timestamptz").execute(&mut writer).await?;
        writer.close().await?;
        assert_eq!((rows, owners().await?), (vec![1, 2], ("ledger".to_owned(), true, vec!["ledger".to_owned(); 2])), "`adopt` takes over the database with its rows");
        assert!(login(recorded_port(&trial.shared().await?, PORT)?, "ledger", &"before".to_owned().into(), "ledger").await.is_err(), "the login has the password the environment records");
        let logins = "SELECT rolcanlogin FROM pg_roles WHERE rolname = 'web_db'";
        assert_eq!(sqlx::query_scalar::<_, bool>(logins).fetch_optional(&mut trial.administered("postgres").await?).await?, Some(false), "the earlier login of the app is closed");

        apply(&declared, &[]).await?;
        let mut databases = trial.shared_databases().await?;
        databases.sort_unstable();
        assert_eq!(databases, ["blog_db", "ledger"], "the app keeps the adopted database once `adopt` is gone");
        Ok(())
    }))
    .await
}

// --- [ROUTES]

#[tokio::test]
async fn a_route_moves_with_each_release_and_survives_an_interrupted_and_a_failed_one() -> Result<(), Box<dyn Error>> {
    let answering = |word: &str| format!("while true; do printf 'HTTP/1.1 200 OK\\r\\nContent-Length: {}\\r\\nConnection: close\\r\\n\\r\\n{word}' | nc -l -p 8080; done", word.len());
    let app = |script: String| json!({ "id": "app:web", "source": source(), "processes": { "serve": { "entry": ["sh", "-c", script], "port": 8080 } } });
    let versions = ["first", "second", "third"].map(answering);
    let [first, second, third] = versions.each_ref().map(serde_json::to_string);
    let (first, second, third, failing) = (first?, second?, third?, serde_json::to_string("exit 3")?);
    Box::pin(prepared("release-route", (json!([app(answering("first"))]), json!([]), None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let stated = |from: &str, to: &str| -> io::Result<()> { fs_err::write(&definition, fs_err::read_to_string(&definition)?.replace(from, to)) };
        let zone = r#""zone":{"cloudflare.zone":{"id":"zone:example.org"}},"#;
        let routes = r#","routes":[{"target":"app:web/process:serve","visibility":"private"}]"#;
        stated(r#""id":"environment:production""#, &format!(r#""id":"environment:production",{zone}"ingress":{{"machine":"machine:web"}}{routes}"#))?;
        let proxy = format!("zirbana.{}.ingress.proxy", trial.project);
        let served = async |held: &Trial| -> Option<String> {
            let command = ["wget", "-qO-", "--header", "Host: example.org", "http://127.0.0.1:8081/"].map(str::to_owned);
            let answer = held.docker.output(&proxy, ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() }).await;
            answer.ok().map(|body| String::from_utf8_lossy(&body).into_owned())
        };
        let applied = async |held: &Trial| -> Result<Partial, Box<dyn Error>> {
            let output = timeout(WITHIN, held.command(&held.author, &["apply", "--json", &environment]).output()).await??;
            Ok(read(&output.stdout).map_err(|error| format!("{error}: {}", String::from_utf8_lossy(&output.stderr)))?)
        };
        let released = applied(trial).await?;
        assert_eq!((released.failures, served(trial).await.as_deref()), (Vec::new(), Some("first")));

        stated(&first, &second)?;
        trial.machine.written();
        let mut controller = trial.command(&trial.author, &["apply", "--json", &environment]).spawn()?;
        timeout(WITHIN, async { while !trial.machine.writes.recv().await.is_none_or(|write| write.starts_with("PUT ") && write.contains("/archive")) {} }).await?;
        controller.kill().await?;
        let open = trial.state().await?.record(&"app:web/release".parse()?).and_then(|record| record.open().map(|request| request.id));
        assert!(open.is_some(), "the interrupted release has switched its routes and holds them in its open request");

        stated(&second, &third)?;
        let replaced = applied(trial).await?;
        assert_eq!((replaced.failures, served(trial).await.as_deref()), (Vec::new(), Some("third")), "another release restores the routes of the interrupted one and moves them");
        let running = trial.workloads().await?.into_iter().filter(|(name, held)| name.contains(".app.web.") && held.state == RUNNING).count();
        assert_eq!(running, 2, "no copy of the interrupted release runs on");

        stated(&third, &failing)?;
        let failed = applied(trial).await?;
        assert_eq!((failed.released, served(trial).await.as_deref()), (BTreeSet::new(), Some("third")), "a failed release leaves the routes where they were");

        stated(&failing, &third)?;
        [(zone, ""), (routes, ""), (r#""port":8080,"#, ""), (r#","port":8080"#, "")].into_iter().try_for_each(|(from, to)| stated(from, to))?;
        let withdrawn = applied(trial).await?;
        let proxies = trial.workloads().await?.into_keys().filter(|name| name.contains(".ingress.")).collect::<Vec<_>>();
        let certificates = trial.docker.volume(&format!("{proxy}.state")).await?.map(|volume| volume.name);
        assert_eq!((withdrawn.failures, proxies, certificates), (Vec::new(), Vec::new(), None), "the proxy and its certificates go with the last route");
        let plan = succeeded(timeout(WITHIN, trial.command(&trial.author, &["plan", &environment]).output()).await??)?;
        assert!(String::from_utf8_lossy(&plan).contains("nothing to change"), "{}", String::from_utf8_lossy(&plan));
        Ok(())
    }))
    .await
}

mod removal;
mod rollback;
