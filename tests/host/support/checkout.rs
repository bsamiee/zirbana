use core::error::Error;
use core::iter;
use core::net::SocketAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::{env, io};

use rustix::process::Signal;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::time::timeout;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Backend, Container, ProgramReference, app, backend, files};
use zirbana_deployment::development::sessions::{SessionKey, SessionProcess};
use zirbana_deployment::host::docker::LocalEngine;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::{NAMESPACE, checkout, home_identity};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Component, Current, Serving, Session};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, Label, Project};
use zirbana_docker_tests::{BUSYBOX, Catalog, Object, Proxy, pull};
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::Occupancy;
use zirbana_leases::server::wait_ready;
use zirbana_state::{Files, Scope};
use zirbana_state_tests::holder;

use super::containers::Containers;
use super::fixtures::{eventually, settles};
use super::{ENGINE, Invocation, Report, Running, WITHIN, home, link_sdk, own, unique};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Workspace {
    pub(crate) root: TempDir,
    pub(crate) home: Arc<TempDir>,
    pub(crate) backend: Name,
    pub(crate) project: Project,
    pub(crate) store: ClaimStore,
    pub(crate) credentials: BTreeMap<String, String>,
    pub(super) base: Backend,
    pub(super) environment: Name,
    pub(super) settings: Vec<(&'static str, OsString)>,
    pub(super) inherits: fn(&str) -> bool,
    pub(super) resolver: Option<PathBuf>,
}

impl Workspace {
    pub(crate) fn local(home: Arc<TempDir>, name: Name) -> io::Result<Self> {
        let root = TempDir::new_in(home.path())?;
        let project = checkout(&name, &fs_err::canonicalize(root.path())?);
        let store = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Checkout { project: &project.name })), &name, None);
        let base = backend(name.to_string());
        Ok(Self {
            root,
            home,
            backend: name,
            project,
            store,
            credentials: BTreeMap::new(),
            base,
            environment: literal!(Name, LOCAL),
            settings: Vec::new(),
            inherits: |variable| ["PATH", "CARGO_HOME"].contains(&variable) || variable.starts_with("RUSTUP_"),
            resolver: None,
        })
    }

    // --- [FILES]

    pub(crate) fn path(&self, name: &str) -> PathBuf { self.home.path().join(name) }

    pub(crate) fn write(&self, file: &str, text: &str) -> io::Result<()> {
        let file = self.root.path().join(file);
        file.parent().map_or(Ok(()), fs_err::create_dir_all)?;
        fs_err::write(file, text)
    }

    pub(crate) fn backend(&self) -> Backend { self.base.clone() }
    pub(crate) fn declare(&self, backend: &Backend) -> io::Result<()> { self.write("backend.ts", &module(&backend.document()?)) }

    // --- [COMMANDS]

    pub(crate) fn engine(&self, arguments: &[&str]) -> Command {
        let mut command = self.resolver.as_ref().map_or_else(|| Command::new(ENGINE), |resolver| resolving(resolver));
        command
            .args(arguments)
            .current_dir(&self.root)
            .env_clear()
            .envs(env::vars_os().filter(|(name, _)| name.to_str().is_some_and(self.inherits)))
            .env("HOME", self.home.path())
            .envs(self.settings.iter().map(|(name, value)| (name, value)))
            .envs(&self.credentials)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    pub(crate) async fn answer<T: DeserializeOwned>(&self, arguments: &[&str]) -> Outcome<T> { self.engine(arguments).answer().await }
    pub(crate) async fn apply(&self) -> Outcome<Report> { self.engine(&["apply", self.environment.as_ref()]).report().await }
    pub(crate) async fn converge(&self) -> Outcome { self.apply().await?.whole().map_err(|failure| format!("{}: {failure}", self.project).into()) }

    pub(crate) async fn deploy(&self, backend: &Backend) -> Outcome {
        self.declare(backend)?;
        self.converge().await
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn resolve_through(&mut self, resolver: core::net::Ipv4Addr) -> io::Result<()> {
        let file = self.path("resolv.conf");
        fs_err::write(&file, format!("nameserver {resolver}\n"))?;
        self.resolver = Some(file);
        Ok(())
    }

    // --- [STATE]

    pub(crate) async fn state(&self) -> Outcome<Snapshot> { Ok(self.store.read(&self.environment).await?) }

    pub(crate) async fn port(&self, container: &Container) -> Outcome<NonZero<u16>> {
        let address = container.address().parse::<Address>()?;
        let recorded = self.state().await?.checkout.and_then(|checkout| checkout.container_ports.get(&address).copied());
        Ok(recorded.ok_or_else(|| format!("no port of {address} is recorded"))?)
    }
}

#[derive(derive_more::Deref)]
pub(crate) struct Checkout {
    #[deref]
    workspace: Workspace,
    pub(crate) docker: Containers,
}

impl Checkout {
    pub(crate) async fn new(purpose: &str) -> Outcome<Self> { Self::of_backend(unique(purpose).parse()?).await }

    pub(crate) async fn of_backend(backend: Name) -> Outcome<Self> {
        let (docker, home) = (local_docker().await?, home()?);
        own(&docker, &[Object::Labelled(&NAMESPACE.key(Label::Home), &home_identity(EngineHome::User(home.path()))?)])?;
        link_sdk(home.path())?;
        Ok(Self::of(&docker, home.into(), backend)?)
    }

    pub(crate) fn beside(&self) -> io::Result<Self> { Self::of(&self.docker, Arc::clone(&self.home), self.backend.clone()) }

    fn of(docker: &Docker, home: Arc<TempDir>, backend: Name) -> io::Result<Self> {
        let images = format!("{NAMESPACE}/{backend}.*/*");
        let workspace = Workspace::local(home, backend)?;
        own(docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &workspace.project.name), Object::Image(&images)])?;
        let socket = docker.host().local_socket().map(|socket| ("DOCKER_HOST", format!("unix://{}", socket.display()).into()));
        let settings = iter::chain(socket, [("ZIRBANA_REAPER", "false".into())]).collect();
        let docker = Containers::of(docker, &workspace.project);
        Ok(Self { workspace: Workspace { settings, ..workspace }, docker })
    }

    // --- [FILES]

    pub(crate) fn track(&self) -> Outcome { Ok(std::process::Command::new("git").args(["init", "--quiet"]).arg(self.root.path()).status()?.exit_ok()?) }

    pub(crate) fn static_site(&self, page: &str) -> Outcome<App> {
        self.write("public/index.html", page)?;
        self.track()?;
        Ok(app("site", files("public")))
    }

    // --- [COMMANDS]

    pub(crate) async fn up(&self) -> Outcome<Up> { Up::start(&mut self.engine(&["up"])).await }
    pub(crate) fn proxy(&self) -> Outcome<Proxy> { Ok(Proxy::new(self.socket()?)?) }
    pub(crate) fn socket(&self) -> Outcome<&Path> { Ok(self.docker.host().local_socket().ok_or("the engine has no local socket")?) }

    // --- [SESSIONS]

    pub(crate) fn with_reaper(mut self) -> Self {
        self.workspace.settings.push(("ZIRBANA_REAPER", "true".into()));
        self
    }

    pub(crate) async fn session_process(&self) -> Outcome<Child> { self.session_through(self.socket()?).await }

    pub(crate) async fn session_through(&self, socket: &Path) -> Outcome<Child> {
        let daemon = self.docker.daemon_id().await?;
        let mut command = self.engine(&["internal", "leases", "--daemon", &daemon, "--grace", "0s", "--idle", "5s", "--docker-socket"]);
        let mut process = command.arg(socket).stderr(Stdio::inherit()).spawn()?;
        timeout(Duration::from_secs(90), wait_ready(process.stdout.take().ok_or("the lease server has no output")?)).await??;
        Ok(process)
    }

    pub(crate) fn fixtures(&self) -> zirbana_fixtures::Engine {
        let environment = iter::chain([("HOME", self.home.path().into())], self.settings.iter().cloned()).map(|(name, value)| (name.into(), value)).collect();
        zirbana_fixtures::Engine { executable: ENGINE.into(), directory: self.root.path().to_owned(), environment }
    }

    pub(crate) async fn sessions(&self) -> Outcome<Endpoint> { Ok(SessionProcess::connect(self.home.path(), &Engine::read(ENGINE.into())?, &self.docker).await?.endpoint()) }

    pub(crate) async fn occupancy(&self, sessions: &Endpoint) -> Outcome<Option<Occupancy>> {
        let sessions = sessions.status::<Vec<(SessionKey, Occupancy)>>().await?.ok_or("the session process has ended")?;
        let own = SessionKey::Checkout(self.project.name.clone());
        Ok(sessions.into_iter().find_map(|(session, occupancy)| (session == own).then_some(occupancy)))
    }

    pub(crate) async fn closed(&self) -> Outcome {
        let sessions = self.sessions().await?;
        settles(async || self.occupancy(&sessions).await, None::<Occupancy>, &format!("the session of {}", self.project)).await
    }
}

pub(crate) struct Up {
    pub(crate) session: Session,
    revision: Option<String>,
    printed: UnboundedReceiver<String>,
    running: Running,
}

impl Up {
    pub(crate) async fn start(command: &mut Command) -> Outcome<Self> {
        let up = Self::open(command).await?;
        whole(&up.session)?;
        Ok(up)
    }

    pub(crate) async fn open(command: &mut Command) -> Outcome<Self> {
        let mut running = command.as_json().stderr(Stdio::inherit()).start()?;
        let mut lines = BufReader::new(running.client.stdout.take().ok_or("`up` has no output")?).lines();
        let (sender, printed) = unbounded_channel();
        drop(tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                drop(sender.send(line));
            }
        }));
        let mut up = Self { session: Session::default(), revision: None, printed, running };
        up.session = up.until(|session| session.settled).await?;
        Ok(up)
    }

    pub(crate) async fn until(&mut self, is_reached: impl Fn(&Session) -> bool) -> Outcome<Session> {
        let mut latest = None;
        let reaching = async {
            while let Some(line) = self.printed.recv().await {
                let session = zirbana::decoding::read::<Session>(line.as_bytes())?;
                if is_reached(&session) {
                    return Ok::<_, Box<dyn Error>>(session);
                }
                latest = Some(session);
            }
            Err("`up` ended".into())
        };
        let reached = timeout(WITHIN, reaching).await.map_err(Into::into).flatten();
        let session = reached.map_err(|reason| format!("{reason} before the case saw what it waits for: {latest:?}"))?;
        self.revision.clone_from(&session.revision);
        Ok(session)
    }

    pub(crate) async fn settled(&mut self) -> Outcome<Session> {
        let former = self.revision.clone();
        self.until(|session| session.settled && session.revision != former).await
    }

    pub(crate) async fn edited(&mut self) -> Outcome<Session> {
        let session = self.settled().await?;
        whole(&session)?;
        Ok(session)
    }

    pub(crate) async fn failed(&mut self) -> Outcome<Session> { self.until(|session| session.settled && session.failure.is_some()).await }

    pub(crate) async fn recovered(&mut self) -> Outcome<Session> {
        let session = self.until(|session| session.settled && session.failure.is_none()).await?;
        whole(&session)?;
        Ok(session)
    }

    pub(crate) async fn interrupted(self) -> Outcome {
        self.running.signal(Signal::INT)?;
        self.running.text().await.map(drop)
    }

    pub(crate) async fn killed(self) -> Outcome { self.running.killed().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn whole(session: &Session) -> Outcome {
    let unfinished = session.components.iter().filter(|(_, component)| component.update.is_some()).collect::<Vec<_>>();
    (session.failure.is_none() && unfinished.is_empty()).ok_or_else(|| format!("the session is incomplete: {:?}, {unfinished:?}", session.failure).into())
}

pub(crate) fn component<'session>(session: &'session Session, address: &str) -> Option<&'session Component> { session.components.get(&address.parse::<Address>().ok()?) }

pub(crate) fn serving(session: &Session, process: impl Into<ProgramReference>) -> Outcome<&Serving> {
    let address = process.into().document()?;
    match component(session, address.as_str().unwrap_or_default()) {
        Some(Component { current: Current::Serving(serving), .. }) => Ok(serving),
        other => Err(format!("{address} does not serve: {other:?}").into()),
    }
}

pub(crate) fn container(session: &Session, process: impl Into<ProgramReference>) -> Outcome<&str> {
    let serving = serving(session, process)?;
    Ok(serving.container.as_deref().ok_or_else(|| format!("the session names no container in {serving:?}"))?)
}

pub(crate) fn served(session: &Session, process: impl Into<ProgramReference>) -> Outcome<SocketAddr> { Ok(serving(session, process)?.ports.first().ok_or("the process serves no port")?.host) }

pub(crate) async fn page(session: &Session, process: impl Into<ProgramReference>) -> Outcome<String> {
    let address = served(session, process)?;
    Ok(timeout(WITHIN, fetched(&format!("http://{address}/"))).await.map_err(|_| format!("nothing ever answered at {address}"))??)
}

pub(crate) async fn fetched(url: &str) -> reqwest::Result<String> { reqwest::get(url).await?.error_for_status()?.text().await }

pub(crate) async fn revise<T>(store: &ClaimStore, environment: &Name, change: impl FnOnce(&mut Snapshot) -> Outcome<T>) -> Outcome<T> {
    let claim = eventually(async || Ok(store.open(environment, Scope::everything(), &holder("tests")).await?)).await?;
    let revised = claim.try_update(change).await;
    claim.release().await?;
    revised
}

pub(crate) fn module(document: &Value) -> String { format!("export default {document};\n") }

async fn local_docker() -> Outcome<Docker> {
    pull(&[Catalog::Engine.references()?, vec![BUSYBOX.to_owned()]].concat())?;
    let home = env::var_os("HOME").map(PathBuf::from).ok_or("no home holds the Docker configuration")?;
    Ok(LocalEngine::find(EngineHome::User(&home))?.connect().await?)
}

fn resolving(resolver: &Path) -> Command {
    const ENTER: &str = r#"mount --bind "$0" /etc/resolv.conf && exec "$@""#;
    let mut command = Command::new("unshare");
    command.args(["--user", "--map-root-user", "--mount", "sh", "-c", ENTER]).arg(resolver).arg(ENGINE);
    command
}
