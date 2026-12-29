use core::error::Error;
use core::future::ready;
use core::net::SocketAddr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;

use futures::StreamExt;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::codec::{FramedRead, LinesCodec};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::Kind;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::host::progress::{Current, Serving, Session};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, Project};
use zirbana_state::Files;

use super::{ENGINE, Report, changes, endpoint, home, link_sdk, own_home, own_project, running, unique};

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
    pub(crate) fn new(docker: &Docker, purpose: &str) -> io::Result<Self> {
        let home = home()?;
        own_home(docker, home.path())?;
        link_sdk(home.path())?;
        Self::of(docker, home.into(), Name::try_new(unique(purpose)).map_err(io::Error::other)?)
    }

    pub(crate) fn beside(&self) -> io::Result<Self> { Self::of(&self.docker, Arc::clone(&self.home), self.backend.clone()) }

    fn of(docker: &Docker, home: Arc<TempDir>, backend: Name) -> io::Result<Self> {
        let root = TempDir::new_in(home.path())?;
        let project = checkout(&backend, &fs_err::canonicalize(root.path())?);
        own_project(docker, &project.name)?;
        Ok(Self { docker: docker.clone(), root, home, backend, project })
    }

    pub(crate) fn define(&self, declared: &Value) -> io::Result<()> {
        let mut document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend });
        document.as_object_mut().into_iter().for_each(|fields| fields.extend(declared.as_object().cloned().unwrap_or_default()));
        fs_err::write(self.compiled(), document.to_string())?;
        fs_err::write(self.root.path().join("backend.ts"), format!("export default {document};\n"))
    }

    fn compiled(&self) -> PathBuf { self.root.path().with_added_extension("json") }

    pub(crate) fn engine(&self, arguments: &[&str]) -> io::Result<Command> { engine(self.home.path(), self.root.path(), arguments) }

    pub(crate) async fn apply(&self) -> Result<Report, Box<dyn Error>> { Report::read(&self.engine(&["apply", "--json"])?.output().await?) }

    pub(crate) async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    pub(crate) async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> { running(&self.docker, &self.project).await }

    pub(crate) async fn changes<T>(&self, work: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> { changes(&self.docker, &self.project, work).await }

    pub(crate) async fn state(&self) -> Result<Snapshot, Box<dyn Error>> {
        let files = Files::new(EngineHome::User(self.home.path()).path(Location::Checkout { project: &self.project.name }));
        Ok(ClaimStore::new(files, &self.backend, None).read(&literal!(Name, "local")).await?)
    }

    pub(crate) async fn up(&self) -> Result<Up, Box<dyn Error>> { Up::start(self.engine(&["up", "--definition"])?.arg(self.compiled())).await }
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
    pub(crate) address: SocketAddr,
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
            Ok(session) => Ok(Self { address: address(&session)?, session, reports, child, diagnostics }),
            Err(failure) => {
                child.kill().await?;
                Err(format!("{failure}\n{}", diagnostics.await??).into())
            }
        }
    }

    pub(crate) async fn interrupted(self) -> Result<(), Box<dyn Error>> {
        kill_process(self.child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("`up` has ended")?, Signal::INT)?;
        let (status, diagnostics) = self.ended().await?;
        status.exit_ok().map_err(|failure| format!("{failure}\n{diagnostics}").into())
    }

    pub(crate) async fn lost(self) -> Result<(), Box<dyn Error>> {
        let (status, diagnostics) = self.ended().await?;
        (!status.success()).ok_or_else(|| format!("`up` outlives the process that held its session\n{diagnostics}").into())
    }

    pub(crate) async fn killed(mut self) -> io::Result<()> { self.child.kill().await }

    async fn ended(mut self) -> Result<(ExitStatus, String), Box<dyn Error>> {
        let status = timeout(Duration::from_mins(1), self.child.wait()).await??;
        Ok((status, self.diagnostics.await??))
    }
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

pub(crate) fn address(session: &Session) -> Result<SocketAddr, Box<dyn Error>> {
    let mut processes = session.components.iter().filter(|(address, _)| address.kind() == Kind::Process);
    let published = processes.find_map(|(_, component)| if let Current::Serving(Serving { ports, .. }) = &component.current { ports.first() } else { None });
    published.map(|port| port.host).ok_or_else(|| format!("no process of the session serves a port: {session:?}").into())
}
