use core::error::Error;
use core::future::ready;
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

use futures::StreamExt;
use rustix::process::Signal;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::codec::{FramedRead, LinesCodec};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{App, Backend, Container, ProcessHandle, app, backend, files};
use zirbana_deployment::development::sessions::{SessionKey, SessionProcess, Status};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::{NAMESPACE, checkout};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Serving, Session};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, Label, Project};
use zirbana_docker_tests::Object;
use zirbana_leases::endpoint::Endpoint;
use zirbana_leases::pool::{Occupancy, State};
use zirbana_state::Files;

use super::containers::Containers;
use super::endpoint::local_docker;
use super::fixtures::{engine_at, until};
use super::{ENGINE, Invocation, Report, WITHIN, home, link_sdk, own, own_home, session_on, signal_client, unique};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WORKSPACES]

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
        let mut command = Command::new(ENGINE);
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

    // --- [STATE]

    pub(crate) async fn state(&self) -> Outcome<Snapshot> { Ok(self.store.read(&self.environment).await?) }

    pub(crate) async fn port(&self, container: &Container) -> Outcome<NonZero<u16>> {
        let address = container.address().parse::<Address>()?;
        let recorded = self.state().await?.checkout.and_then(|checkout| checkout.container_ports.get(&address).copied());
        Ok(recorded.ok_or_else(|| format!("no port of {address} is recorded"))?)
    }
}

// --- [CHECKOUTS]

#[derive(derive_more::Deref)]
pub(crate) struct Checkout {
    #[deref]
    workspace: Workspace,
    pub(crate) docker: Containers,
}

impl Checkout {
    pub(crate) async fn new(purpose: &str) -> Outcome<Self> { Self::of_backend(Name::try_new(unique(purpose))?).await }

    pub(crate) async fn of_backend(backend: Name) -> Outcome<Self> {
        let (docker, home) = (local_docker().await?, home()?);
        own_home(&docker, home.path())?;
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

    pub(crate) fn define(&self, declared: &Value) -> io::Result<()> { self.write("backend.ts", &module(&with(json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend }), declared))) }

    pub(crate) fn track(&self) -> Outcome { Ok(std::process::Command::new("git").args(["init", "--quiet"]).arg(self.root.path()).status()?.exit_ok()?) }

    pub(crate) fn static_site(&self, page: &str) -> Outcome<App> {
        self.write("public/index.html", page)?;
        self.track()?;
        Ok(app("site", files("public")))
    }

    // --- [COMMANDS]

    pub(crate) async fn apply(&self) -> Outcome<Report> { self.engine(&["apply"]).report().await }

    pub(crate) async fn converge(&self) -> Outcome { self.apply().await?.whole() }

    pub(crate) async fn up(&self) -> Outcome<Up> { Up::start(&mut self.engine(&["up"])).await }

    pub(crate) fn socket(&self) -> Outcome<&Path> { Ok(self.docker.host().local_socket().ok_or("the engine has no local socket")?) }

    // --- [SESSIONS]

    pub(crate) async fn session_process(&self) -> io::Result<Child> { session_on(self.home.path(), &self.docker, false).await }

    pub(crate) fn fixtures(&self) -> io::Result<zirbana_fixtures::Engine> { engine_at(self.home.path(), self.root.path()) }

    pub(crate) async fn sessions(&self) -> Outcome<Endpoint> { Ok(SessionProcess::connect(self.home.path(), &Engine::read(ENGINE.into())?, &self.docker).await?.endpoint()) }

    pub(crate) async fn occupancy(&self, sessions: &Endpoint) -> Outcome<Option<Occupancy>> {
        let Status { sessions, .. } = sessions.status().await?.ok_or("the session process has ended")?;
        let own = SessionKey::Checkout(self.project.name.clone());
        Ok(sessions.into_iter().find_map(|(session, occupancy)| (session == own).then_some(occupancy)))
    }

    pub(crate) async fn closed(&self) -> Outcome {
        let sessions = self.sessions().await?;
        let is_settled = |left: &Option<Occupancy>| matches!(left, None | Some(Occupancy { state: State::Unclosed(Some(_)), .. }));
        let left = until(async || self.occupancy(&sessions).await, is_settled).await?;
        left.is_none().ok_or_else(|| format!("the session of {} never ended: {left:?}", self.project.name).into())
    }
}

// --- [SESSIONS]

pub(crate) struct Up {
    pub(crate) session: Session,
    revision: Option<String>,
    reports: UnboundedReceiver<Result<Session, Box<dyn Error + Send + Sync>>>,
    child: Child,
    diagnostics: JoinHandle<io::Result<String>>,
}

impl Up {
    pub(crate) async fn start(command: &mut Command) -> Outcome<Self> {
        let up = Self::open(command).await?;
        whole(&up.session)?;
        Ok(up)
    }

    pub(crate) async fn open(command: &mut Command) -> Outcome<Self> {
        let mut child = command.arg("--json").spawn()?;
        let (output, mut errors) = child.stdout.take().zip(child.stderr.take()).ok_or("`up` has no output")?;
        let (sender, reports) = unbounded_channel();
        let printed = FramedRead::new(output, LinesCodec::new()).map(|line| Ok::<_, Box<dyn Error + Send + Sync>>(zirbana::decoding::read::<Session>(line?.as_bytes())?));
        drop(tokio::spawn(printed.for_each(move |session| {
            drop(sender.send(session));
            ready(())
        })));
        let diagnostics = tokio::spawn(async move {
            let mut text = String::new();
            errors.read_to_string(&mut text).await.map(|_| text)
        });
        let mut up = Self { session: Session::default(), revision: None, reports, child, diagnostics };
        match up.until(|session| session.settled).await {
            Ok(session) => Ok(Self { session, ..up }),
            Err(failure) => {
                up.child.kill().await?;
                Err(format!("{failure}\n{}", up.diagnostics.await??).into())
            }
        }
    }

    pub(crate) async fn until(&mut self, reached: impl Fn(&Session) -> bool) -> Outcome<Session> {
        let mut latest = None;
        let reaching = async {
            loop {
                match self.reports.recv().await.transpose().map_err(|failure| -> Box<dyn Error> { failure })? {
                    Some(session) if reached(&session) => break Ok(Some(session)),
                    None => break Ok::<_, Box<dyn Error>>(None),
                    earlier => latest = earlier,
                }
            }
        };
        let session = timeout(WITHIN, reaching).await.unwrap_or(Ok(None))?;
        let session = session.ok_or_else(|| format!("`up` ended or stood still before the case saw what it waits for: {latest:?}"))?;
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

    pub(crate) async fn interrupted(mut self) -> Outcome {
        signal_client(&self.child, Signal::INT)?;
        let status = timeout(Duration::from_mins(1), self.child.wait()).await.map_err(|_| "`up` runs on after the interrupt")??;
        let diagnostics = self.diagnostics.await??;
        status.exit_ok().map_err(|failure| format!("{failure}\n{diagnostics}").into())
    }

    pub(crate) async fn killed(mut self) -> io::Result<()> { self.child.kill().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn whole(session: &Session) -> Outcome {
    let unfinished = session.components.iter().filter(|(_, component)| component.update.is_some()).collect::<Vec<_>>();
    (session.failure.is_none() && unfinished.is_empty()).ok_or_else(|| format!("the session is incomplete: {:?}, {unfinished:?}", session.failure).into())
}

pub(crate) fn serving(session: &Session, process: impl Into<ProcessHandle>) -> Outcome<&Serving> {
    let address = process.into().address()?;
    match session.components.get(&address.parse()?).map(|component| &component.current) {
        Some(Current::Serving(serving)) => Ok(serving),
        current => Err(format!("{address} does not serve: {current:?}").into()),
    }
}

pub(crate) fn container(session: &Session, process: impl Into<ProcessHandle>) -> Outcome<&str> {
    let serving = serving(session, process)?;
    Ok(serving.container.as_deref().ok_or_else(|| format!("the session names no container in {serving:?}"))?)
}

pub(crate) fn served(session: &Session, process: impl Into<ProcessHandle>) -> Outcome<SocketAddr> { Ok(serving(session, process)?.ports.first().ok_or("the process serves no port")?.host) }

pub(crate) async fn page(session: &Session, process: impl Into<ProcessHandle>) -> Outcome<String> {
    let address = served(session, process)?;
    let answering = async { reqwest::get(format!("http://{address}/")).await?.error_for_status()?.text().await };
    Ok(timeout(WITHIN, answering).await.map_err(|_| format!("nothing ever answered at {address}"))??)
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn module(document: &Value) -> String { format!("export default {document};\n") }

pub(crate) fn with(mut declared: Value, fields: &Value) -> Value {
    declared.as_object_mut().into_iter().for_each(|object| object.extend(fields.as_object().cloned().unwrap_or_default()));
    declared
}
