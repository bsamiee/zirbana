use core::{error::Error, net::SocketAddr};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::{env, thread};

use jiff::Timestamp;
use serde_json::Value;
use tempfile::TempDir;
use tokio::runtime::Builder;
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::checkout;
use zirbana_deployment::state::{Claim, ClaimStore, Snapshot};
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
mod session;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [PROJECTS]

struct Project {
    folder: TempDir,
    home: TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> io::Result<Self> {
        let project = Self { folder: TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, home: TempDir::new_in("/tmp")? };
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

    async fn open_claim(&self, environment: &str) -> Result<Claim, Box<dyn Error>> {
        let backend = literal!(Name, "tools");
        let checkout = checkout(&backend, &fs_err::canonicalize(&self.folder)?).name;
        let location = if environment == LOCAL { Location::Checkout { project: &checkout } } else { Location::Directory(Directory::Store) };
        let store = ClaimStore::new(Files::new(EngineHome::User(self.home.path()).path(location)), &backend, None);
        let holder = Holder { user: "1000".to_owned(), host: "laptop".to_owned(), program: "zirbana".to_owned(), command: "up".to_owned(), started: Timestamp::now() };
        Ok(store.open(&environment.parse()?, Scope::everything(), &holder).await?)
    }

    fn claim(&self, environment: &str) -> Result<Claim, Box<dyn Error>> { Builder::new_current_thread().enable_all().build()?.block_on(self.open_claim(environment)) }

    fn update_state(&self, environment: &str, change: impl FnOnce(&mut Snapshot) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
        Builder::new_current_thread().enable_all().build()?.block_on(async {
            let claim = self.open_claim(environment).await?;
            claim.update(change).await?;
            Ok(claim.release().await?)
        })
    }
}

// --- [COMMAND_OUTPUT]

#[derive(Debug, PartialEq, Eq)]
struct CommandOutput {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

impl From<Output> for CommandOutput {
    fn from(Output { status, stdout, stderr }: Output) -> Self { Self { status: status.code(), stdout: String::from_utf8_lossy_owned(stdout), stderr: String::from_utf8_lossy_owned(stderr) } }
}

impl CommandOutput {
    fn capture(command: &mut Command) -> io::Result<Self> { command.output().map(Self::from) }
}

fn parse_json(text: &str) -> io::Result<Value> {
    let mut document = serde_json::Deserializer::from_str(text);
    let value = serde_path_to_error::deserialize(&mut document).map_err(io::Error::other)?;
    document.end().map_err(|error| io::Error::other(format!("{error}: {text}")))?;
    Ok(value)
}

// --- [PEERS]

fn http_refusal(status: &'static str) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let address = listener.local_addr()?;
    thread::spawn(move || {
        listener.incoming().flatten().for_each(|mut asked| {
            thread::spawn(move || {
                let head = BufReader::new(&asked).lines().take_while(|line| line.as_ref().is_ok_and(|line| !line.is_empty())).collect::<io::Result<Vec<_>>>()?.join("\n");
                let code = status.split(' ').skip(1).collect::<String>();
                let body = format!("<Error><Code>{code}</Code><Message><![CDATA[The request is refused. It said {head}]]></Message></Error>");
                write!(asked, "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
            });
        });
    });
    Ok(address)
}

// --- [PROCESS_FIFO]

struct ProcessFifo(PathBuf);

impl ProcessFifo {
    const HOLDING: &str = "exec 3>alive; sleep 600 & echo holding >&3; exec sleep 600";

    fn new(folder: &Path) -> io::Result<Self> {
        let path = folder.join("alive");
        let made = Command::new("mkfifo").arg(&path).status()?;
        made.success().then_some(Self(path)).ok_or_else(|| io::Error::other(format!("mkfifo {made}")))
    }

    fn wait_for_writer(&self) -> io::Result<BufReader<File>> {
        let mut holders = BufReader::new(fs_err::File::open(&self.0)?.into_file());
        holders.read_line(&mut String::new())?;
        Ok(holders)
    }
}

fn wait_for_eof(mut holders: BufReader<File>) -> io::Result<()> { io::copy(&mut holders, &mut io::sink()).map(drop) }
