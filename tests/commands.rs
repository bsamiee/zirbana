use core::error::Error;
use core::net::{Ipv4Addr, SocketAddr};
use core::time::Duration;
use std::env;
use std::fs::File;
use std::io::{self, Seek};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use axum::{Router, extract::Request, http::StatusCode};
use itertools::Itertools;
use jiff::Timestamp;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use rustix::io::{Errno, read, retry_on_intr};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sysexits::{ExitCode, error::TryFromExitStatusError};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::runtime::{Builder, Runtime};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::checkout;
use zirbana_deployment::requests::OperationResult;
use zirbana_deployment::state::{Claim, ClaimStore, Snapshot};
use zirbana_monitoring::probes::ProbeIdentity;
use zirbana_state::{Files, Holder, Scope};

// --- [MODULES] -------------------------------------------------------------------------

mod definition;
mod exec;
mod generate;
mod interruption;
mod logs;
mod mcp;
mod objectives;
mod outcomes;
mod prune;
mod rebind;
mod restores;
mod secrets;

// --- [FIXTURES] ------------------------------------------------------------------------

const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "tools", environment: "production", name: "cart", location: "office" };

// --- [PROJECTS]

struct Project {
    folder: TempDir,
    home: TempDir,
}

impl Project {
    fn outside_checkout() -> io::Result<Self> { Ok(Self { folder: tempfile::Builder::new().prefix("team's checkout #").tempdir()?, home: TempDir::new_in("/tmp")? }) }

    fn new(files: &[(&str, &str)]) -> io::Result<Self> {
        let project = Self { folder: TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?, home: TempDir::new_in("/tmp")? };
        files.iter().try_for_each(|(name, text)| {
            let path = project.folder.path().join(name);
            fs_err::create_dir_all(path.with_file_name(""))?;
            fs_err::write(path, text.replace("<version>", env!("CARGO_PKG_VERSION")))
        })?;
        Ok(project)
    }

    fn declaring(definition: &str) -> io::Result<Self> {
        let project = Self::new(&[("backend.ts", &format!(r#"export default {{ schema: "<version>", backend: "tools", {definition} }};"#))])?;
        ["site", "web", "worker"].into_iter().try_for_each(|app| fs_err::create_dir(project.path(app)))?;
        Ok(project)
    }

    fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    fn docker(&self) -> PathBuf { self.home.path().join("docker.sock") }

    fn probing<'argument>(&self, arguments: impl IntoIterator<Item = &'argument str>) -> Command {
        let mut command = self.engine(&["telemetry"]);
        command.args(arguments).args(["--namespace", PROBE.namespace, "--environment", PROBE.environment, "--name", PROBE.name, "--location", PROBE.location]);
        command
    }

    fn engine(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command
            .args(arguments)
            .current_dir(&self.folder)
            .env_clear()
            .envs(env::vars_os().filter(|(name, _)| name.to_str().is_some_and(|name| ["PATH", "CARGO_HOME"].contains(&name) || name.starts_with("RUSTUP_"))))
            .env("HOME", self.home.path())
            .env("DOCKER_HOST", format!("unix://{}", self.docker().display()))
            .env("PYTHONPATH", concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::null());
        command
    }

    fn invoke<T: DeserializeOwned>(&self, name: &str, input: impl Serialize) -> io::Result<OperationResult<T>> {
        let mut arguments = tempfile::tempfile()?;
        serde_json::to_writer(&mut arguments, &input)?;
        arguments.rewind()?;
        CommandOutput::capture(self.engine(&["internal", "operation", name]).stdin(arguments))?.report(ExitCode::Ok)
    }

    fn store(&self, environment: &str) -> io::Result<ClaimStore> {
        let backend = literal!(Name, "tools");
        let home = EngineHome::User(self.home.path());
        let folder = match environment {
            LOCAL => home.path(Location::Checkout { project: &checkout(&backend, &fs_err::canonicalize(&self.folder)?).name }),
            _ => home.path(Location::Directory(Directory::Store)),
        };
        Ok(ClaimStore::new(Files::new(folder), &backend, None))
    }

    async fn open_claim(&self, environment: &str) -> Result<Claim, Box<dyn Error>> {
        let holder = Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana".to_owned(), command: "up".to_owned(), started: Timestamp::now() };
        Ok(self.store(environment)?.open(&environment.parse()?, Scope::everything(), &holder).await?)
    }

    fn claim(&self, environment: &str) -> Result<Claim, Box<dyn Error>> { Builder::new_current_thread().enable_all().build()?.block_on(self.open_claim(environment)) }

    fn update_state(&self, environment: &str, change: impl FnOnce(&mut Snapshot) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
        Builder::new_current_thread().enable_all().build()?.block_on(async {
            let claim = self.open_claim(environment).await?;
            let updated = claim.update(change).await;
            updated.and(claim.release().await.map_err(Into::into))
        })
    }
}

// --- [COMMAND_OUTPUT]

#[derive(Debug, PartialEq, Eq)]
struct CommandOutput {
    status: Result<ExitCode, TryFromExitStatusError>,
    stdout: String,
    stderr: String,
}

impl From<Output> for CommandOutput {
    fn from(Output { status, stdout, stderr }: Output) -> Self {
        Self { status: ExitCode::try_from(status), stdout: String::from_utf8_lossy_owned(stdout), stderr: String::from_utf8_lossy_owned(stderr) }
    }
}

impl CommandOutput {
    fn capture(command: &mut Command) -> io::Result<Self> { command.output().map(Self::from) }

    #[track_caller]
    fn report<T: DeserializeOwned>(&self, status: ExitCode) -> io::Result<T> {
        assert_eq!(self.status, Ok(status), "{self:?}");
        zirbana::decoding::read(self.stdout.as_bytes()).map_err(io::Error::other)
    }
}

fn parse_json(text: &str) -> io::Result<Value> { zirbana::decoding::read(text.as_bytes()).map_err(io::Error::other) }

// --- [PEERS]

fn http_refusal(status: StatusCode) -> io::Result<(SocketAddr, (AbortOnDropHandle<io::Result<()>>, Runtime))> {
    let code = status.canonical_reason().unwrap_or(status.as_str()).replace(' ', "");
    let router = Router::new().fallback(move |request: Request| {
        let headers = request.headers().iter().format_with("\n", |(name, value), out| out(&format_args!("{name}: {}", String::from_utf8_lossy(value.as_bytes()))));
        let body = format!("<Error><Code>{code}</Code><Message><![CDATA[{} {}\n{headers}]]></Message></Error>", request.method(), request.uri());
        async move { (status, body) }
    });
    let runtime = Builder::new_multi_thread().worker_threads(1).enable_all().build()?;
    let listener = runtime.block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
    let address = listener.local_addr()?;
    let server = AbortOnDropHandle::new(runtime.spawn(axum::serve(listener, router).into_future()));
    Ok((address, (server, runtime)))
}

// --- [PROCESS_FIFO]

struct ProcessFifo<Endpoint = PathBuf> {
    alive: Endpoint,
    hold: Endpoint,
}

impl ProcessFifo {
    const HOLDING: &str = "exec 3>alive 4<hold; cat <&4 & echo holding >&3; exec cat <&4";
    const TIMEOUT: Duration = Duration::from_secs(15);

    fn new(folder: &Path) -> io::Result<Self> {
        let [alive, hold] = ["alive", "hold"].map(|name| folder.join(name));
        [&alive, &hold].into_iter().try_for_each(|path| mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR))?;
        Ok(Self { alive, hold })
    }

    fn wait_for_writer(&self) -> io::Result<ProcessFifo<File>> {
        let endpoints = |path: &Path| -> io::Result<_> {
            let endpoint = |access| retry_on_intr(|| open(path, access | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty())).map(File::from);
            Ok((endpoint(OFlags::RDONLY)?, endpoint(OFlags::WRONLY)?))
        };
        let (_until_holding, hold) = endpoints(&self.hold)?;
        let (alive, _until_ready) = endpoints(&self.alive)?;
        (read_signal(&alive, Instant::now() + Self::TIMEOUT)? > 0).ok_or(io::ErrorKind::UnexpectedEof)?;
        Ok(ProcessFifo { alive, hold })
    }
}

fn read_signal(holders: &File, deadline: Instant) -> io::Result<usize> {
    let receive = || {
        let remaining = deadline.checked_duration_since(Instant::now()).ok_or(Errno::TIMEDOUT)?;
        let limit = Timespec::try_from(remaining).map_err(|_| Errno::INVAL)?;
        match poll(&mut [PollFd::new(holders, PollFlags::IN)], Some(&limit))? {
            0 => Err(Errno::TIMEDOUT),
            _ => read(holders, &mut [0; 64]),
        }
    };
    loop {
        match receive() {
            Err(Errno::INTR | Errno::AGAIN) => {}
            signal => return signal.map_err(Into::into),
        }
    }
}

fn wait_for_eof(ProcessFifo { alive, hold }: ProcessFifo<File>) -> io::Result<()> {
    let deadline = Instant::now() + ProcessFifo::TIMEOUT;
    while read_signal(&alive, deadline)? != 0 {}
    drop(hold);
    Ok(())
}
