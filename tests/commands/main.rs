#![feature(array_try_map, default_field_values, deref_patterns, exit_status_error)]

use core::fmt::Debug;
use core::time::Duration;
use std::env;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, PipeWriter, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use jiff::Timestamp;
use rustix::fs::{CWD, Mode, mkfifoat};
use serde::de::DeserializeOwned;
use serde_json::Value;
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe::{OpenOptions, Receiver, Sender};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::{literal, reference::LOCAL};
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::Backend;
use zirbana_deployment::Failure;
use zirbana_deployment::host::ownership;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::requests::OperationResult;
use zirbana_deployment::state::{Claim, ClaimStore, Snapshot};
use zirbana_monitoring::probes::ProbeIdentity;
use zirbana_state::{Files, Holder, Scope};

use self::commands::{Invocation, Running, Variant};

// --- [MODULES] -------------------------------------------------------------------------

mod checkouts;
#[path = "../host/support/commands.rs"]
mod commands;
mod definition;
mod delivery;
mod exec;
mod interruption;
mod mcp;
mod monitoring;
mod outcomes;
mod restores;
mod secrets;

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(15);

const PROBE: ProbeIdentity<'static> = ProbeIdentity { namespace: "tools", environment: "production", name: "cart", location: "office" };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROJECTS]

struct Project {
    folder: TempDir,
    home: TempDir,
    definition: Option<PathBuf>,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> io::Result<Self> {
        let project = Self { folder: tempfile::Builder::new().prefix("team's checkout #").tempdir()?, home: TempDir::new_in("/tmp")?, definition: None };
        fs_err::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana/evaluation.ts"), project.evaluator())?;
        files.iter().try_for_each(|(name, text)| project.write(name, text))?;
        Ok(project)
    }

    fn declaring(backend: &Backend) -> io::Result<Self> {
        let document = backend.document()?;
        let project = Self::new(&[("backend.json", &document.to_string())])?;
        let mut apps = document.get("apps").and_then(Value::as_array).into_iter().flatten().filter_map(|app| app["id"].as_str()?.strip_prefix("app:"));
        apps.try_for_each(|app| fs_err::create_dir(project.path(app)))?;
        Ok(Self { definition: Some(project.path("backend.json")), ..project })
    }

    // --- [FILES]

    fn path(&self, name: &str) -> PathBuf { self.folder.path().join(name) }

    fn write(&self, name: &str, text: &str) -> io::Result<()> {
        let path = self.path(name);
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, text.replace("<version>", env!("CARGO_PKG_VERSION")))
    }

    fn evaluator(&self) -> PathBuf { self.home.path().join("bundle #1.ts") }

    fn docker(&self) -> PathBuf { self.home.path().join("docker.sock") }

    // --- [COMMANDS]

    fn engine(&self, arguments: &[&str]) -> Command {
        const INHERITED: [&str; 4] = ["PATH", "CARGO_HOME", "https_proxy", "SSL_CERT_FILE"];
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        let compiled = self.definition.iter().flat_map(|definition| [OsStr::new("--directory"), self.folder.path().as_os_str(), OsStr::new("--definition"), definition.as_os_str()]);
        command
            .args(compiled)
            .args(arguments)
            .current_dir(&self.folder)
            .env_clear()
            .envs(env::vars_os().filter(|(name, _)| name.to_str().is_some_and(|name| INHERITED.contains(&name) || name.starts_with("RUSTUP_"))))
            .env("HOME", self.home.path())
            .env("ZIRBANA_DEFINITION_CRATE", concat!(env!("CARGO_MANIFEST_DIR"), "/../crates/definition/declarations"))
            .env("ZIRBANA_EVALUATOR", self.evaluator())
            .env("PYTHONPATH", concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/python/zirbana/python"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            .through(&self.docker())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command
    }

    fn at_home(&self, arguments: &[&str]) -> Command {
        let mut command = self.engine(arguments);
        command.current_dir(&self.home);
        command
    }

    fn probing(&self, arguments: &[&str]) -> Command {
        let mut command = self.engine(&["telemetry"]);
        command.args(arguments).args(["--namespace", PROBE.namespace, "--environment", PROBE.environment, "--name", PROBE.name, "--location", PROBE.location]);
        command
    }

    async fn invoke<T: DeserializeOwned>(&self, operation: &str, arguments: &Value) -> Outcome<OperationResult<T>> {
        self.engine(&["internal", "operation", operation]).stdin(input(&arguments.to_string())?).start()?.answer().await
    }

    // --- [STATE]

    fn checkout(&self) -> io::Result<zirbana_docker::Project> { Ok(ownership::checkout(&literal!(Name, "tools"), &fs_err::canonicalize(&self.folder)?)) }

    fn place(&self, location: Location<'_>) -> PathBuf { EngineHome::User(self.home.path()).path(location) }

    fn state_folder(&self, environment: &str) -> io::Result<PathBuf> {
        Ok(match environment {
            LOCAL => self.place(Location::Checkout { project: &self.checkout()?.name }),
            _ => self.place(Location::Store),
        })
    }

    fn store(&self, environment: &str) -> io::Result<ClaimStore> { Ok(ClaimStore::new(Files::new(self.state_folder(environment)?), &literal!(Name, "tools"), None)) }

    async fn claim(&self, environment: &str) -> Outcome<Claim> {
        let holder = Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana".to_owned(), command: "up".to_owned(), started: Timestamp::now() };
        Ok(self.store(environment)?.open(&environment.parse()?, Scope::everything(), &holder).await?)
    }

    async fn update_state(&self, environment: &str, change: impl FnOnce(&mut Snapshot)) -> Outcome {
        let claim = self.claim(environment).await?;
        let updated = claim.update(change).await;
        Ok(updated.and(claim.release().await)?)
    }
}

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
    async fn ended(mut self) -> Outcome {
        timeout(WITHIN, self.alive.read_to_end(&mut Vec::new())).await??;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

impl Running {
    async fn unanswered(self, status: ExitCode) -> Outcome<String> {
        let output = self.ended(WITHIN).await?;
        let is_unanswered = ExitCode::try_from(output.status) == Ok(status) && output.stdout.is_empty() && !output.stderr.is_empty();
        is_unanswered.ok_or_else(|| format!("{status:?} with a reason and without an answer is expected: {output:?}"))?;
        Ok(String::from_utf8(output.stderr)?)
    }
}

async fn hurried<T>(command: &mut Command, event: impl AsyncFn() -> io::Result<T>) -> Outcome<(Duration, Running, T)> {
    let mut limit = Duration::from_millis(125);
    loop {
        let mut running = command.env("ZIRBANA_TIMEOUT", format!("{}ms", limit.as_millis())).start()?;
        match running.until(event()).await {
            Ok(reached) => break Ok((limit, running, reached?)),
            Err(ended) if limit > WITHIN / 4 => break Err(ended),
            Err(_) => limit *= 2,
        }
    }
}

// --- [ANSWERS]

fn failure<T: Debug>(answer: OperationResult<T>) -> Outcome<Box<Failure<T>>> { answer.into_result().map_or_else(Ok, |completed| Err(format!("a failure is expected: {completed:?}").into())) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn module(backend: &Backend) -> io::Result<String> { Ok(format!("export default {};\n", backend.document()?)) }

fn input(text: &str) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(text.as_bytes())?;
    file.rewind()?;
    Ok(file)
}

fn unread() -> io::Result<PipeWriter> { io::pipe().map(|(_, writer)| writer) }
