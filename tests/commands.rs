mod emit;
mod exec;
mod mcp;
mod observation;
mod plan;
mod session;
mod state;
mod tend;

use core::time::Duration;
use std::fs::File;
use std::io::{self, BufRead, ErrorKind, Seek};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread;

use jiff::Timestamp;
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::Value;
use tempfile::TempDir;
use tokio::runtime::Builder;
use tokio::time::Instant;
use zirbana::literal;
use zirbana::reference::LOCAL;
use zirbana_deployment::development::checkouts::{Checkout, CheckoutDocker};
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::ownership::checkout;
use zirbana_deployment::state::ClaimStore;
use zirbana_state::{Files, Holder, Scope, StateFailure};

// --- [CHECKOUTS] -----------------------------------------------------------------------

fn records(home: &Path, root: &Path) -> (ClaimStore, PathBuf) {
    let backend = literal!(Name, "tools");
    let folder = EngineHome::User(home).path(Location::Checkout { project: &checkout(&backend, root).name });
    (ClaimStore::new(Files::new(folder.clone()), &backend, None), folder)
}

fn stored<T>(work: impl Future<Output = Result<T, StateFailure>>) -> io::Result<T> { Builder::new_current_thread().enable_all().build()?.block_on(work).map_err(io::Error::other) }

fn register(home: &Path, root: &Path, docker: Option<CheckoutDocker>) -> io::Result<PathBuf> {
    let (store, folder) = records(home, root);
    let [user, host, program, command] = ["1000", "laptop", "zirbana", "up"].map(str::to_owned);
    let holder = Holder { user, host, program, command, started: Timestamp::UNIX_EPOCH };
    stored(async {
        let claim = store.open(&literal!(Name, LOCAL), Scope::everything(), &holder).await?;
        let registering = claim.update(|state| {
            state.contents.checkout = Some(Checkout { folder: root.into(), docker });
            Ok::<_, StateFailure>(())
        });
        registering.await?;
        claim.release().await
    })?;
    Ok(folder)
}

fn registered(home: &Path, root: &Path) -> io::Result<Option<Checkout>> {
    let (store, _) = records(home, root);
    Ok(stored(store.read(&literal!(Name, LOCAL)))?.contents.checkout)
}

// --- [PROCESSES] -----------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(20);

struct Group(Pid);

impl Drop for Group {
    fn drop(&mut self) { kill_process_group(self.0, Signal::KILL).unwrap_or_default(); }
}

struct Process {
    child: Child,
    group: Option<Group>,
    stdout: Option<File>,
    stderr: Option<File>,
}

impl Process {
    fn start(command: &mut Command, stdout: Option<File>) -> io::Result<Self> { Self::spawn(command, stdout, true, true) }

    fn captured(command: &mut Command) -> io::Result<Output> { Self::start(command, Some(tempfile::tempfile()?))?.output() }

    fn session(command: &mut Command, stdout: Option<File>) -> io::Result<Self> {
        let capture_errors = stdout.is_some();
        Self::spawn(command, stdout, false, capture_errors)
    }

    fn spawn(command: &mut Command, stdout: Option<File>, grouped: bool, capture_errors: bool) -> io::Result<Self> {
        let stderr = capture_errors.then(tempfile::tempfile).transpose()?;
        if let Some(file) = &stdout {
            command.stdout(file.try_clone()?);
        }
        if let Some(file) = &stderr {
            command.stderr(file.try_clone()?);
        }
        if grouped {
            command.process_group(0);
        }
        let child = command.spawn()?;
        let group = grouped.then(|| Group(Pid::from_child(&child)));
        Ok(Self { child, group, stdout, stderr })
    }

    fn wait(&mut self) -> io::Result<ExitStatus> { until(|| self.child.try_wait(), "command to exit") }

    fn output(&mut self) -> io::Result<Output> {
        let status = self.wait()?;
        let read = |file: &mut File| -> io::Result<Vec<u8>> {
            file.rewind()?;
            let mut bytes = Vec::new();
            io::copy(file, &mut bytes)?;
            Ok(bytes)
        };
        let stdout = self.stdout.as_mut().map(read).transpose()?.unwrap_or_default();
        let stderr = self.stderr.as_mut().map(read).transpose()?.unwrap_or_default();
        Ok(Output { status, stdout, stderr })
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        match self.group.take() {
            Some(group) => drop(group),
            None => drop(self.child.kill()),
        }
        drop(self.child.wait());
    }
}

// --- [PROJECTS] -------------------------------------------------------------------------

struct Project {
    root: TempDir,
    home: TempDir,
}

impl Project {
    fn new(definition: &str) -> io::Result<Self> {
        let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        let home = TempDir::new_in("/tmp")?;
        fs_err::write(root.path().join("backend.ts"), definition.replace("<version>", env!("CARGO_PKG_VERSION")))?;
        Ok(Self { root, home })
    }

    fn command(&self) -> Command {
        let mut command = engine(self.home.path());
        command.current_dir(self.root.path());
        command
    }

    fn path(&self) -> &Path { self.root.path() }
}

fn engine(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
    command
        .current_dir(home)
        .env("HOME", home)
        .env("DOCKER_HOST", format!("unix://{}", home.join("docker.sock").display()))
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOPPLER_TOKEN")
        .env_remove("ZIRBANA_DIR")
        .env_remove("ZIRBANA_LOG")
        .env_remove("ZIRBANA_STARTED")
        .stdin(Stdio::null());
    command
}

// --- [SOCKETS] -------------------------------------------------------------------------

fn bounded(connection: UnixStream) -> io::Result<UnixStream> {
    connection.set_nonblocking(false)?;
    connection.set_read_timeout(Some(DEADLINE))?;
    connection.set_write_timeout(Some(DEADLINE))?;
    Ok(connection)
}

fn receive(reader: &mut impl BufRead) -> io::Result<Value> {
    let mut line = String::new();
    match reader.read_line(&mut line)? {
        0 => Err(ErrorKind::UnexpectedEof.into()),
        _ => zirbana::decoding::read(line.as_bytes()).map_err(io::Error::other),
    }
}

fn accepted(listener: &UnixListener) -> io::Result<UnixStream> {
    let next = || match listener.accept() {
        Ok((connection, _)) => bounded(connection).map(Some),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    };
    until(next, "a connection")
}

fn until<T>(mut observe: impl FnMut() -> io::Result<Option<T>>, awaited: &str) -> io::Result<T> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        match observe()? {
            Some(seen) => return Ok(seen),
            None if Instant::now() >= deadline => return Err(io::Error::new(ErrorKind::TimedOut, format!("waiting for {awaited}"))),
            None => thread::sleep(Duration::from_millis(5)),
        }
    }
}
