#![feature(default_field_values, deref_patterns)]

use core::error::Error;
use core::time::Duration;
use std::env;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use axum::Router;
use jiff::Timestamp;
use rustix::fs::{CWD, Mode, mkfifoat};
use rustix::io::{Errno, read};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sysexits::{ExitCode, error::TryFromExitStatusError};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::UnixListener;
use tokio::net::unix::pipe::{OpenOptions, Receiver, Sender};
use tokio::time::{sleep, timeout};
use tokio_util::task::AbortOnDropHandle;
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::RunHandle;
use zirbana_deployment::host::ownership::checkout;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::requests::OperationResult;
use zirbana_deployment::state::{Claim, ClaimStore, Snapshot};
use zirbana_monitoring::probes::ProbeIdentity;
use zirbana_state::{Files, Holder, Scope};

// --- [MODULES] -------------------------------------------------------------------------

mod checkouts;
mod definition;
mod delivery;
mod exec;
mod interruption;
mod mcp;
mod monitoring;
mod outcomes;
mod restores;
mod secrets;

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(15);

const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "tools", environment: "production", name: "cart", location: "office" };

// --- [PROJECTS]

struct Project {
    folder: TempDir,
    home: TempDir,
    compiled: Option<PathBuf>,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> io::Result<Self> {
        let project = Self { folder: tempfile::Builder::new().prefix("team's checkout #").tempdir()?, home: TempDir::new_in("/tmp")?, compiled: None };
        fs_err::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana/evaluation.ts"), project.evaluator())?;
        files.iter().try_for_each(|(name, text)| {
            let path = project.path(name);
            fs_err::create_dir_all(path.with_file_name(""))?;
            fs_err::write(path, text.replace("<version>", env!("CARGO_PKG_VERSION")))
        })?;
        Ok(project)
    }

    fn declaring(definition: &Value) -> io::Result<Self> {
        let project = Self::new(&[("backend.json", &document(definition))])?;
        ["site", "web", "worker"].into_iter().try_for_each(|app| fs_err::create_dir(project.path(app)))?;
        Ok(Self { compiled: Some(project.path("backend.json")), ..project })
    }

    fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    fn evaluator(&self) -> PathBuf { self.home.path().join("bundle #1.ts") }

    fn docker(&self) -> PathBuf { self.home.path().join("docker.sock") }

    fn probing<'argument>(&self, arguments: impl IntoIterator<Item = &'argument str>) -> Command {
        let mut command = self.engine(&["telemetry"]);
        command.args(arguments).args(["--namespace", PROBE.namespace, "--environment", PROBE.environment, "--name", PROBE.name, "--location", PROBE.location]);
        command
    }

    fn engine(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        let compiled = self.compiled.iter().flat_map(|definition| [OsStr::new("--directory"), self.folder.path().as_os_str(), OsStr::new("--definition"), definition.as_os_str()]);
        command
            .args(compiled)
            .args(arguments)
            .current_dir(&self.folder)
            .env_clear()
            .envs(env::vars_os().filter(|(name, _)| name.to_str().is_some_and(|name| ["PATH", "CARGO_HOME"].contains(&name) || name.starts_with("RUSTUP_"))))
            .env("HOME", self.home.path())
            .env("DOCKER_HOST", format!("unix://{}", self.docker().display()))
            .env("ZIRBANA_DEFINITION_CRATE", concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/definition/declarations"))
            .env("ZIRBANA_EVALUATOR", self.evaluator())
            .env("PYTHONPATH", concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .stdin(Stdio::null());
        command
    }

    fn engine_within(&self, limit: Duration, arguments: &[&str]) -> Command { self.engine(&[&["--timeout", &format!("{}ms", limit.as_millis())], arguments].concat()) }

    fn invoke<T: DeserializeOwned>(&self, name: &str, arguments: &Value) -> io::Result<OperationResult<T>> {
        CommandOutput::capture(self.engine(&["internal", "operation", name]).stdin(input(&arguments.to_string())?))?.report(ExitCode::Ok)
    }

    fn state_folder(&self, environment: &str) -> io::Result<PathBuf> {
        let home = EngineHome::User(self.home.path());
        Ok(match environment {
            LOCAL => home.path(Location::Checkout { project: &checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&self.folder)?).name }),
            _ => home.path(Location::Store),
        })
    }

    fn store(&self, environment: &str) -> io::Result<ClaimStore> { Ok(ClaimStore::new(Files::new(self.state_folder(environment)?), &literal!(Name, "tools"), None)) }

    async fn claim(&self, environment: &str) -> Result<Claim, Box<dyn Error>> {
        let holder = Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana".to_owned(), command: "up".to_owned(), started: Timestamp::now() };
        Ok(self.store(environment)?.open(&environment.parse()?, Scope::everything(), &holder).await?)
    }

    async fn update_state(&self, environment: &str, change: impl FnOnce(&mut Snapshot) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
        let claim = self.claim(environment).await?;
        let updated = claim.update(change).await;
        updated.and(claim.release().await.map_err(Into::into))
    }
}

fn document(definition: &Value) -> String {
    let parts = [json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": "tools" }), definition.clone()];
    parts.into_iter().filter_map(|part| part.as_object().cloned()).flatten().collect::<Value>().to_string()
}

fn input(text: &str) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(text.as_bytes())?;
    file.rewind()?;
    Ok(file)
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

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
enum Submission {
    Receipt(RunHandle),
}

fn parse_json(text: &str) -> io::Result<Value> { zirbana::decoding::read(text.as_bytes()).map_err(io::Error::other) }

async fn given_time<T>(attempt: impl AsyncFn(Duration) -> io::Result<Option<T>>) -> io::Result<T> {
    let growing = async {
        let mut limit = Duration::from_millis(125);
        loop {
            match attempt(limit).await? {
                Some(reached) => break Ok(reached),
                None => limit *= 2,
            }
        }
    };
    timeout(WITHIN, growing).await?
}

// --- [DOCKER]

fn serve(socket: &Path, docker: Router) -> io::Result<AbortOnDropHandle<io::Result<()>>> { Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(socket)?, docker).into_future()))) }

// --- [PROCESS_TREES]

struct ProcessFifo {
    alive: PathBuf,
    hold: PathBuf,
}

impl ProcessFifo {
    const HOLDING: &str = "exec 3>alive 4<hold; cat <&4 & echo holding >&3; exec cat <&4";

    fn new(folder: &Path) -> io::Result<Self> {
        let [alive, hold] = ["alive", "hold"].map(|name| folder.join(name));
        [&alive, &hold].into_iter().try_for_each(|path| mkfifoat(CWD, path, Mode::RUSR | Mode::WUSR))?;
        Ok(Self { alive, hold })
    }

    async fn started(&self) -> io::Result<ProcessTree> {
        let ends = |path: &Path| Ok::<_, io::Error>((OpenOptions::new().open_receiver(path)?, OpenOptions::new().open_sender(path)?));
        let ((mut alive, _until_started), (_until_opened, hold)) = (ends(&self.alive)?, ends(&self.hold)?);
        alive.read_u8().await?;
        Ok(ProcessTree { alive, _hold: hold })
    }
}

struct ProcessTree {
    alive: Receiver,
    _hold: Sender,
}

impl ProcessTree {
    async fn ended(self) -> io::Result<()> {
        loop {
            match read(&self.alive, &mut [0_u8; 64]) {
                Ok(0) => break Ok(()),
                Ok(_) => (),
                Err(Errno::AGAIN) => sleep(Duration::from_millis(10)).await,
                Err(failure) => break Err(failure.into()),
            }
        }
    }
}
