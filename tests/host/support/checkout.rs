use core::error::Error;
use core::net::SocketAddr;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::process::Stdio;

use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tokio::time::timeout;
use zirbana::literal;
use zirbana::names::Name;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::checkout;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_docker::{Docker, Project};
use zirbana_state::Files;

use super::{ENGINE, Report, changes, endpoint, home, own_home, own_project, running, session, unique};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Checkout {
    pub(crate) docker: Docker,
    pub(crate) root: TempDir,
    pub(crate) home: TempDir,
    pub(crate) backend: Name,
    pub(crate) project: Project,
}

impl Checkout {
    pub(crate) fn new(docker: &Docker, purpose: &str) -> io::Result<Self> {
        let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, home()?);
        let backend = Name::try_new(unique(purpose)).map_err(io::Error::other)?;
        let project = checkout(&backend, &fs_err::canonicalize(root.path())?);
        own_project(docker, &project.name)?;
        own_home(docker, home.path())?;
        Ok(Self { docker: docker.clone(), root, home, backend, project })
    }

    pub(crate) fn define(&self, stated: &Value) -> io::Result<()> {
        let mut document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": self.backend });
        document.as_object_mut().into_iter().for_each(|fields| fields.extend(stated.as_object().cloned().unwrap_or_default()));
        fs_err::write(self.root.path().join("backend.ts"), format!("export default {document};\n"))
    }

    pub(crate) fn engine(&self, arguments: &[&str]) -> io::Result<Command> {
        let mut command = Command::new(ENGINE);
        command
            .args(arguments)
            .current_dir(self.root.path())
            .env_clear()
            .envs(std::env::var_os("PATH").map(|path| ("PATH", path)))
            .env("HOME", self.home.path())
            .env("DOCKER_HOST", endpoint::docker_host()?)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        Ok(command)
    }

    pub(crate) async fn apply(&self) -> Result<Report, Box<dyn Error>> { Report::read(&self.engine(&["apply", "--json"])?.output().await?) }

    pub(crate) async fn converge(&self) -> Result<(), Box<dyn Error>> { self.apply().await?.whole() }

    pub(crate) async fn running(&self) -> Result<BTreeMap<String, String>, Box<dyn Error>> { running(&self.docker, &self.project).await }

    pub(crate) async fn changes<T>(&self, work: impl Future<Output = Result<T, Box<dyn Error>>>) -> Result<(T, Vec<String>), Box<dyn Error>> { changes(&self.docker, &self.project, work).await }

    pub(crate) async fn state(&self) -> Result<Snapshot, Box<dyn Error>> {
        let files = Files::new(EngineHome::User(self.home.path()).path(Location::Checkout { project: &self.project.name }));
        Ok(ClaimStore::new(files, &self.backend, None).read(&literal!(Name, "local")).await?)
    }

    pub(crate) async fn up(&self) -> Result<Up, Box<dyn Error>> {
        let session = session(self.home.path()).await?;
        let mut child = self.engine(&["up"])?.spawn()?;
        let mut lines = BufReader::new(child.stdout.take().ok_or("up has no output")?).lines();
        let Some(address) = printed(&mut lines, served).await? else {
            let mut refusal = String::new();
            child.stderr.take().ok_or("up has no diagnostics")?.read_to_string(&mut refusal).await?;
            return Err(format!("up ends before its app is ready: {refusal}").into());
        };
        Ok(Up { address, lines, child, session })
    }
}

pub(crate) struct Up {
    pub(crate) address: SocketAddr,
    lines: Lines<BufReader<ChildStdout>>,
    child: Child,
    session: Child,
}

impl Up {
    pub(crate) async fn printed<T>(&mut self, found: impl Fn(&str) -> Option<T>) -> Result<T, Box<dyn Error>> {
        printed(&mut self.lines, found).await?.ok_or_else(|| "up ended before it printed what the case waits for".into())
    }

    pub(crate) async fn interrupted(self) -> Result<(), Box<dyn Error>> {
        let Self { mut child, mut session, .. } = self;
        kill_process(child.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("up has ended")?, Signal::INT)?;
        let ending = async { (child.wait().await, session.wait().await) };
        let (ended, released) = timeout(Duration::from_mins(1), ending).await?;
        Ok(ended?.exit_ok().and(released?.exit_ok())?)
    }

    pub(crate) async fn killed(self) -> Result<(), Box<dyn Error>> {
        let Self { mut child, mut session, .. } = self;
        session.kill().await?;
        let ended = timeout(Duration::from_mins(1), child.wait()).await??;
        (!ended.success()).ok_or_else(|| "up outlives the process that held its session".into())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn served(line: &str) -> Option<SocketAddr> { line.split_once(" ready at ")?.1.split_once(" (")?.0.parse().ok() }

async fn printed<T>(lines: &mut Lines<BufReader<ChildStdout>>, found: impl Fn(&str) -> Option<T>) -> Result<Option<T>, Box<dyn Error>> {
    let reading = async {
        while let Some(line) = lines.next_line().await? {
            if let Some(value) = found(&line) {
                return Ok::<_, io::Error>(Some(value));
            }
        }
        Ok(None)
    };
    Ok(timeout(Duration::from_mins(5), reading).await??)
}
