use core::fmt;
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::OnceLock;
use std::sync::nonpoison::Mutex;

use uuid::Uuid;

use crate::image;
use crate::images::reference;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Object<'name> {
    Named(&'name str),
    Labelled(&'name str, &'name str),
    Image(&'name str),
}

impl fmt::Display for Object<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Named(name) => write!(formatter, r#"{{"name":["^/?{name}$"]}}"#),
            Self::Labelled(key, value) => write!(formatter, r#"{{"label":["{key}={value}"]}}"#),
            Self::Image(reference) => write!(formatter, r#"{{"reference":["{reference}"]}}"#),
        }
    }
}

pub(crate) struct Reaper {
    client: Child,
    input: ChildStdin,
    answers: BufReader<ChildStdout>,
}

impl Reaper {
    pub(crate) fn command(engine: Option<&str>) -> io::Result<Command> {
        let (image, standard) = (reference("curl")?, Path::new("/var/run/docker.sock"));
        let socket = match engine {
            None if cfg!(target_os = "linux") => engine_socket()?,
            _ => standard,
        };
        let mount = format!("type=bind,src={},dst={}", socket.display(), standard.display());
        let mut command = Command::new("docker");
        command
            .args(["run", "--rm", "--interactive", "--user=0", "--network=none", "--log-driver=none", "--env=STOP=0", "--mount", &mount, "--entrypoint=sh", &image, "-c"])
            .arg(include_str!("../../../../crates/containers/docker/projects/reaper.sh"))
            .envs(engine.map(|engine| ("DOCKER_HOST", engine)));
        Ok(command)
    }

    fn start(engine: Option<&str>) -> io::Result<Self> {
        image("curl")?;
        let mut client = Self::command(engine)?.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let (input, output) = client.stdin.take().zip(client.stdout.take()).ok_or_else(|| io::Error::other("the reaper opened no streams"))?;
        Ok(Self { client, input, answers: BufReader::new(output) })
    }

    fn hold(&mut self, object: Object<'_>) -> io::Result<()> {
        let mut answer = String::new();
        let exchange = writeln!(self.input, "{object}").and_then(|()| self.answers.read_line(&mut answer));
        match (exchange, answer.trim_end()) {
            (Ok(_), "0") => Ok(()),
            (exchange, answer) => {
                self.client.kill()?;
                let mut reason = String::new();
                self.client.stderr.take().map(|mut errors| errors.read_to_string(&mut reason)).transpose()?;
                Err(io::Error::other(format!("nothing reaps {object}: {exchange:?} {answer} {reason}")))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn own(engine: Option<&str>, objects: &[Object<'_>]) -> io::Result<()> {
    static REAPERS: Mutex<BTreeMap<Option<String>, Reaper>> = Mutex::new(BTreeMap::new());
    let engine = engine.map(str::to_owned);
    let mut reapers = REAPERS.lock();
    let mut reaper = match reapers.remove(&engine) {
        Some(reaper) => reaper,
        None => Reaper::start(engine.as_deref())?,
    };
    objects.iter().try_for_each(|&object| reaper.hold(object))?;
    reapers.insert(engine, reaper);
    Ok(())
}

pub fn unique_name(purpose: &str) -> io::Result<String> {
    let name = format!("{purpose}-{}", Uuid::new_v4().simple());
    own(None, &[Object::Named(&name), Object::Image(&name)])?;
    Ok(name)
}

pub fn docker(arguments: &[&str], input: &str) -> io::Result<String> {
    let mut child = Command::new("docker").args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    child.stdin.take().map(|mut stdin| stdin.write_all(input.as_bytes())).transpose()?;
    let output = child.wait_with_output()?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_ascii().to_owned();
    if output.status.success() { Ok(text(&output.stdout)) } else { Err(io::Error::other(format!("docker {}: {}", arguments.join(" "), text(&output.stderr)))) }
}

pub fn engine_socket() -> io::Result<&'static Path> {
    static SOCKET: OnceLock<PathBuf> = OnceLock::new();
    let find = || {
        let host = docker(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"], "")?;
        host.strip_prefix("unix://").map(PathBuf::from).ok_or_else(|| io::Error::other(format!("`docker` uses {host}, which is no local socket")))
    };
    SOCKET.get_or_try_init(find).map(PathBuf::as_path)
}
