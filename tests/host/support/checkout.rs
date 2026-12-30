use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use futures::StreamExt;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_util::codec::{FramedRead, LinesCodec};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_deployment::development::sessions::{SessionKey, SessionProcess, Status};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::ownership::{Component, NAMESPACE, checkout};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Serving, Session};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, Label, Project};
use zirbana_docker_tests::Object;
use zirbana_leases::pool::{Occupancy, State};
use zirbana_state::Files;

use super::{BUSYBOX, ENGINE, Report, changes, endpoint, home, link_sdk, own, own_home, running, session_on, unique};

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_mins(2);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHECKOUTS]

pub(crate) struct Checkout {
    pub(crate) docker: Docker,
    pub(crate) root: TempDir,
    pub(crate) home: Arc<TempDir>,
    pub(crate) backend: Name,
    pub(crate) project: Project,
}

impl Checkout {
    pub(crate) fn new(docker: &Docker, purpose: &str) -> io::Result<Self> { Self::of_backend(docker, Name::try_new(unique(purpose)).map_err(io::Error::other)?) }

    pub(crate) fn of_backend(docker: &Docker, backend: Name) -> io::Result<Self> {
        let home = home()?;
        own_home(docker, home.path())?;
        link_sdk(home.path())?;
        Self::of(docker, home.into(), backend)
    }

    pub(crate) fn beside(&self) -> io::Result<Self> { Self::of(&self.docker, Arc::clone(&self.home), self.backend.clone()) }

    fn of(docker: &Docker, home: Arc<TempDir>, backend: Name) -> io::Result<Self> {
        let root = TempDir::new_in(home.path())?;
        let project = checkout(&backend, &fs_err::canonicalize(root.path())?);
        own(docker, &[Object::Labelled(&NAMESPACE.key(Label::Project), &project.name), Object::Image(&format!("{NAMESPACE}/{}/*", project.name))])?;
        Ok(Self { docker: docker.clone(), root, home, backend, project })
    }

    pub(crate) fn write(&self, file: &str, text: &str) -> io::Result<()> {
        let file = self.root.path().join(file);
        file.parent().map_or(Ok(()), fs_err::create_dir_all)?;
        fs_err::write(file, text)
    }

    pub(crate) fn define(&self, declared: &Value) -> io::Result<()> {
        let document = with(json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend }), declared);
        fs_err::write(self.compiled(), document.to_string())?;
        self.write("backend.ts", &format!("export default {document};\n"))
    }

    fn compiled(&self) -> PathBuf { self.root.path().with_added_extension("json") }

    pub(crate) fn engine(&self, arguments: &[&str]) -> io::Result<Command> { engine(self.home.path(), self.root.path(), arguments) }

    pub(crate) async fn apply(&self) -> Result<Report, Box<dyn Error>> { Report::read(&self.engine(&["apply", "--json"])?.output().await?) }

    pub(crate) async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    pub(crate) async fn up(&self) -> Result<Up, Box<dyn Error>> { Up::start(self.engine(&["up", "--definition"])?.arg(self.compiled())).await }

    pub(crate) async fn components(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        let running = self.docker.project_containers(&self.project).await?.into_iter().filter(|held| held.state == Some(RUNNING));
        Ok(running.filter_map(|held| Some((Address::from(&Component::read(held.labels.as_ref())?).to_string(), held.id?))).collect())
    }

    pub(crate) async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> { running(&self.docker, &self.project).await }

    pub(crate) async fn changes<T>(&self, work: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> {
        let marker = unique("events");
        own(&self.docker, &[Object::Named(&marker)])?;
        changes(&self.docker, &self.project, &marker, work).await
    }

    pub(crate) fn store(&self) -> ClaimStore { ClaimStore::new(Files::new(EngineHome::User(self.home.path()).path(Location::Checkout { project: &self.project.name })), &self.backend, None) }

    pub(crate) async fn state(&self) -> Result<Snapshot, Box<dyn Error>> { Ok(self.store().read(&literal!(Name, "local")).await?) }

    pub(crate) async fn session_process(&self) -> io::Result<Child> { session_on(self.home.path(), &self.docker, false).await }

    pub(crate) async fn closed(&self) -> Result<(), Box<dyn Error>> {
        let (engine, key) = (Engine::read(ENGINE.into())?, SessionKey::checkout(self.project.name.as_str()));
        let endpoint = SessionProcess::connect(self.home.path(), &engine, &self.docker).await?.endpoint();
        let mut observer = endpoint.connect().await?.ok_or("the session process ended before anybody saw the end of its session")?;
        let closing = async {
            loop {
                let Status { sessions, .. } = observer.status().await?;
                match sessions.into_iter().find(|(session, _)| *session == key) {
                    None => break Ok::<_, Box<dyn Error>>(()),
                    Some((_, Occupancy { state: State::Unclosed(Some(reason)), .. })) => break Err(reason.into()),
                    Some(_) => sleep(Duration::from_millis(20)).await,
                }
            }
        };
        timeout(WITHIN, closing).await.map_err(|_| format!("the session of {} never ended", self.project.name))?
    }
}

// --- [SESSIONS]

pub(crate) struct Reports(UnboundedReceiver<Result<Session, Box<dyn Error + Send + Sync>>>);

impl From<ChildStdout> for Reports {
    fn from(output: ChildStdout) -> Self {
        let (sender, sessions) = unbounded_channel();
        let printed = FramedRead::new(output, LinesCodec::new()).map(|line| Ok::<_, Box<dyn Error + Send + Sync>>(zirbana::decoding::read::<Session>(line?.as_bytes())?));
        drop(tokio::spawn(printed.for_each(move |session| {
            drop(sender.send(session));
            ready(())
        })));
        Self(sessions)
    }
}

impl Reports {
    pub(crate) async fn until(&mut self, reached: impl Fn(&Session) -> bool) -> Result<Session, Box<dyn Error>> {
        let mut latest = None;
        let reaching = async {
            loop {
                match self.0.recv().await.transpose().map_err(|failure| -> Box<dyn Error> { failure })? {
                    Some(session) if reached(&session) => break Ok(Some(session)),
                    None => break Ok::<_, Box<dyn Error>>(None),
                    earlier => latest = earlier,
                }
            }
        };
        let session = timeout(WITHIN, reaching).await.unwrap_or(Ok(None))?;
        session.ok_or_else(|| format!("`up` ended or stood still before the case saw what it waits for: {latest:?}").into())
    }

    pub(crate) async fn edited(&mut self, earlier: &Session) -> Result<Session, Box<dyn Error>> { self.until(|session| session.settled && session.revision != earlier.revision).await }
}

pub(crate) struct Up {
    pub(crate) session: Session,
    pub(crate) reports: Reports,
    child: Child,
    diagnostics: JoinHandle<io::Result<String>>,
}

impl Up {
    pub(crate) async fn start(command: &mut Command) -> Result<Self, Box<dyn Error>> {
        let mut child = command.arg("--json").spawn()?;
        let mut reports = Reports::from(child.stdout.take().ok_or("`up` has no output")?);
        let mut errors = child.stderr.take().ok_or("`up` has no diagnostics")?;
        let diagnostics = tokio::spawn(async move {
            let mut text = String::new();
            errors.read_to_string(&mut text).await.map(|_| text)
        });
        match reports.until(|session| session.settled).await {
            Ok(session) => Ok(Self { session, reports, child, diagnostics }),
            Err(failure) => {
                child.kill().await?;
                Err(format!("{failure}\n{}", diagnostics.await??).into())
            }
        }
    }

    pub(crate) async fn interrupted(mut self) -> Result<(), Box<dyn Error>> {
        kill_process(self.child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("`up` has ended")?, Signal::INT)?;
        let status = timeout(Duration::from_mins(1), self.child.wait()).await.map_err(|_| "`up` runs on after the interrupt")??;
        let diagnostics = self.diagnostics.await??;
        status.exit_ok().map_err(|failure| format!("{failure}\n{diagnostics}").into())
    }

    pub(crate) async fn killed(mut self) -> io::Result<()> { self.child.kill().await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn engine(home: &Path, root: &Path, arguments: &[&str]) -> io::Result<Command> {
    let mut command = Command::new(ENGINE);
    command
        .args(arguments)
        .current_dir(root)
        .env_clear()
        .envs(std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(|name| ["PATH", "CARGO_HOME"].contains(&name) || name.starts_with("RUSTUP_"))))
        .env("HOME", home)
        .env("DOCKER_HOST", endpoint::docker_host()?)
        .env("ZIRBANA_REAPER", "false")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    Ok(command)
}

pub(crate) fn whole(session: &Session) -> Result<(), Box<dyn Error>> {
    let unfinished = session.components.iter().filter(|(_, component)| component.update.is_some()).collect::<Vec<_>>();
    (session.failure.is_none() && unfinished.is_empty()).ok_or_else(|| format!("the session is incomplete: {:?}, {unfinished:?}", session.failure).into())
}

pub(crate) fn serving<'session>(session: &'session Session, workload: &str) -> Result<&'session Serving, Box<dyn Error>> {
    match session.components.get(&workload.parse()?).map(|component| &component.current) {
        Some(Current::Serving(serving)) => Ok(serving),
        current => Err(format!("{workload} does not serve: {current:?}").into()),
    }
}

pub(crate) async fn page(session: &Session, process: &str) -> Result<String, Box<dyn Error>> {
    let address = serving(session, process)?.ports.first().ok_or("the process serves no port")?.host;
    let answering = async { reqwest::get(format!("http://{address}/")).await?.error_for_status()?.text().await };
    Ok(timeout(WITHIN, answering).await.map_err(|_| format!("{process} never answered at {address}"))??)
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn with(mut declared: Value, fields: &Value) -> Value {
    declared.as_object_mut().into_iter().for_each(|object| object.extend(fields.as_object().cloned().unwrap_or_default()));
    declared
}

pub(crate) fn httpd() -> Value { json!({ "entry": ["httpd", "-f", "-p", "8080", "-h", "/srv"], "port": 8080, "keep": { "stop": { "signal": "KILL" } } }) }

pub(crate) fn printing(name: &str, page: &str) -> Value {
    json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "files": { "/srv/index.html": page }, "processes": { "web": httpd() } })
}

pub(crate) fn site(trial: &Checkout, page: &str) -> Result<Value, Box<dyn Error>> {
    trial.write("public/index.html", page)?;
    std::process::Command::new("git").args(["init", "--quiet"]).arg(trial.root.path()).status()?.exit_ok()?;
    Ok(json!({ "id": "app:site", "source": { "files": { "folder": "public" } } }))
}
