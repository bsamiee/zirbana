use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::{env, io};

use bollard::query_parameters::ListContainersOptions;
use futures::future::OptionFuture;
use futures::{TryStreamExt, future, stream};
use hex_literal::hex;
use nonempty_collections::{IntoIteratorExt, NEVec, NonEmptyIterator, nev};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use validated::Validated;
use zirbana_document::literal;
use zirbana_document::host::{Os, Scope};
use zirbana_document::identity::Id;
use zirbana_document::local::{CommandLine, Daemon, Docker, Program};
use zirbana_document::measure::Size;
use zirbana_document::process::{Keep, Restart, Start};
use zirbana_document::wire::read;
use zirbana_plan::folder::{EngineHome, GUEST, Own, Subfolder, kept};

use crate::error::DockerError;
use crate::access::{RELEASE, SCRIPT, SCRIPT_SHA256};
use crate::download::{Packed, installed};
use crate::endpoint::{FORWARDED, SOCKET};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const LISTED: [&str; 3] = ["list", "--json", GUEST];

const START: [&str; 3] = ["start", "--tty=false", GUEST];

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guest {
    Make,
    Made { running: bool, edits: Option<NEVec<String>> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn file(docker: &Docker, script: &str) -> String {
    const IMAGES: &str = "template:_images/debian-13";
    const INSTALL: &str = "/usr/local/lib/zirbana/install.sh";
    let Docker { cpus, memory, start: _ } = docker;
    let raise = format!(
        "#!/bin/sh\nset -eu\n\
         version=5:\"$PARAM_release\"-\n\
         case \"$(dpkg-query -W -f '${{Version}}' docker-ce 2>/dev/null || true)\" in\n\
         \"$version\"*) exit 0 ;;\n\
         '') exec sh {INSTALL} --version \"$PARAM_release\" ;;\n\
         *) exec env DEBIAN_FRONTEND=noninteractive apt-get install --yes --allow-downgrades \"docker-ce=$version*\" \"docker-ce-cli=$version*\" ;;\n\
         esac\n"
    );
    let provision = json!([
        { "mode": "data", "path": INSTALL, "content": script, "permissions": "755" },
        { "mode": "system", "script": raise },
        {
            "mode": "yq",
            "path": "/etc/systemd/system/docker.socket.d/override.conf",
            "format": "ini",
            "expression": ".Socket.SocketUser=\"{{.User}}\"",
        },
    ]);
    let guest = [
        ("vmType", Value::from("vz")),
        ("base", Value::from(IMAGES)),
        ("containerd", json!({ "system": false, "user": false })),
        ("param", json!({ "release": RELEASE.to_string() })),
        ("provision", provision),
        ("hostResolver", json!({ "hosts": { "host.docker.internal": "host.lima.internal" } })),
        ("portForwards", json!([{ "guestSocket": SOCKET, "hostSocket": format!("{{{{.Dir}}}}/{FORWARDED}") }])),
    ];
    let file = iter::chain(guest, cpus.map(NonZero::get).map(|count| ("cpus", Value::from(count))))
        .chain(memory.map(|Size(bytes)| bytes.get()).map(whole).map(|bytes| ("memory", Value::from(bytes.to_string()))))
        .collect::<Value>();
    format!("{file:#}\n")
}

pub fn guest(docker: &Docker, home: &Path, listing: Option<&[u8]>, needs: bool) -> Result<Option<Guest>, DockerError> {
    #[derive(Deserialize)]
    struct Listed {
        status: Status,
        cpus: u16,
        memory: u64,
        param: Param,
    }
    #[derive(Deserialize)]
    struct Param {
        release: String,
    }
    #[derive(Deserialize)]
    enum Status {
        Running,
        Stopped,
        Broken,
    }
    const UNIX_PATH_MAX: usize = 104;
    const LONGEST_SOCK: &str = "ssh.sock.1234567890123456";
    let guest = match listing {
        None => Guest::Make,
        Some(printed) => {
            let Listed { status, cpus: listed, memory: held, param: Param { release } } = read(printed)?;
            let Docker { cpus, memory, start: _ } = docker;
            let edits = [
                cpus.filter(|count| count.get() != listed).map(|count| format!(".cpus = {count}")),
                memory.map(|Size(stated)| stated.get()).map(whole).filter(|&bytes| bytes != held).map(|bytes| format!(".memory = \"{bytes}\"")),
                match release.parse::<Version>() {
                    Ok(version) if version == RELEASE => None,
                    Ok(_) | Err(semver::Error { .. }) => Some(format!(".param.release = \"{RELEASE}\"")),
                },
            ];
            let running = match status {
                Status::Running => true,
                Status::Stopped | Status::Broken => false,
            };
            Guest::Made { running, edits: edits.into_iter().flatten().try_into_nonempty_iter().map(NonEmptyIterator::collect) }
        }
    };
    let acts = needs
        || match &guest {
            Guest::Make => false,
            Guest::Made { running, edits: _ } => *running,
        };
    acts.then(|| {
        let (socket, bytes) = (kept(EngineHome::User(home), Own::Guest).join(LONGEST_SOCK), home.as_os_str().len());
        let tail = socket.as_os_str().len().saturating_sub(bytes);
        (socket.as_os_str().len() < UNIX_PATH_MAX).ok_or_else(|| DockerError::Home { home: home.to_owned(), bytes, longest: (UNIX_PATH_MAX - 1).saturating_sub(tail) })?;
        Ok(guest)
    })
    .transpose()
}

#[must_use]
pub fn steps(guest: &Guest) -> Vec<Vec<&str>> {
    match guest {
        Guest::Make => vec![vec!["start", "--name", GUEST, "--tty=false", "-"]],
        Guest::Made { running: true, edits: None } => Vec::new(),
        Guest::Made { running: false, edits: None } => vec![START.to_vec()],
        Guest::Made { running, edits: Some(edits) } => {
            let edit = iter::chain(["edit", "--tty=false"], edits.iter().flat_map(|change| ["--set", change.as_str()])).chain([GUEST]).collect();
            iter::chain(running.then(|| vec!["stop", GUEST]), [edit, START.to_vec()]).collect()
        }
    }
}

pub fn agent(home: &Path) -> Result<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>, DockerError> {
    const LOCKF: Program = Program::absolute("/usr/bin/lockf");
    let text = |own| kept(EngineHome::User(home), own).into_os_string().into_string().map_err(|unread| DockerError::NonUtf8Path { path: PathBuf::from(unread) });
    let (limactl, lima, bin, lock) = (text(Own::Limactl)?, text(Own::In(Subfolder::Lima))?, text(Own::In(Subfolder::Bin))?, text(Own::GuestLock)?);
    let id = Id::try_from(literal!(Name, "lima")).map_err(|refusal| DockerError::Refused(nev![refusal]))?;
    Ok(Daemon {
        id,
        command: CommandLine { program: LOCKF, arguments: iter::chain(["-k".to_owned(), lock, limactl], START.map(str::to_owned)).collect() },
        scope: Scope::User,
        env: BTreeMap::from([(literal!(VariableName, "LIMA_HOME"), lima), (literal!(VariableName, "PATH"), format!("{bin}:{}", Os::Macos.default_path()))]),
        keep: Keep { start: Start::Login, restart: Restart::Always, .. },
        on: (),
        ..
    })
}

fn whole(bytes: u64) -> u64 { bytes.max(bytesize::MIB) / bytesize::MIB * bytesize::MIB }

pub async fn observe_guest(home: &Path, path: &OsStr) -> Result<Option<Vec<u8>>, DockerError> {
    let instance = kept(EngineHome::User(home), Own::Guest);
    if fs_err::tokio::try_exists(&instance).await? {
        let runner = kept(EngineHome::User(home), Own::Limactl);
        if !fs_err::tokio::try_exists(&runner).await? {
            return Err(DockerError::GuestRunner { instance, runner });
        }
        let mut command = limactl(home, path)?;
        let output = command.args(LISTED).stderr(io::stderr()).output().await?;
        ended(&command, output.status)?;
        Ok(Some(output.stdout))
    } else {
        Ok(None)
    }
}

pub async fn running(docker: &crate::endpoint::Docker) -> Result<Vec<String>, DockerError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    Ok(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect())
}

pub async fn prepared(home: &Path) -> Result<String, NEVec<DockerError>> {
    const LIMA: (&str, [u8; 32]) = cfg_select! {
        target_arch = "aarch64" =>
            ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-arm64.tar.gz", hex!("b7af444bd8f91d3c307477e562f2cf3bd7595d62b9429185e4fa841563578cfc")),
        target_arch = "x86_64" =>
            ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-x86_64.tar.gz", hex!("d58bc7d6b8158d638720d8c8fdb17eb58527dfead6a29a5b60f48a35ee4a65a6")),
    };
    let ((url, sha256), script) = (LIMA, kept(EngineHome::User(home), Own::Install));
    fs_err::tokio::create_dir_all(kept(EngineHome::User(home), Own::In(Subfolder::Lima))).await.map_err(DockerError::from)?;
    let unpacked = installed(url, sha256, Packed::Tarball { root: kept(EngineHome::User(home), Own::Folder), member: "./bin/limactl" });
    let placed = installed(SCRIPT, SCRIPT_SHA256, Packed::File { program: script.clone() });
    let (lima, install) = future::join(unpacked, placed).await;
    Validated::from(lima).map2(Validated::from(install), |(), ()| ()).ok()?;
    Ok(fs_err::tokio::read_to_string(script).await.map_err(DockerError::from)?)
}

pub async fn carried(guest: &Guest, file: &str, home: &Path, path: &OsStr) -> Result<(), DockerError> {
    let input = match guest {
        Guest::Make => Stdio::piped,
        Guest::Made { running: _, edits: _ } => Stdio::null,
    };
    let ran = async |step: &[&str]| {
        let mut command = limactl(home, path)?;
        let mut child = command.args(step).stdin(input()).stdout(io::stderr()).spawn()?;
        let fed = OptionFuture::from(child.stdin.take().map(async move |mut stdin| stdin.write_all(file.as_bytes()).await));
        let (status, written) = future::join(child.wait(), fed).await;
        ended(&command, status?)?;
        written.transpose()?;
        Ok::<_, DockerError>(())
    };
    stream::iter(steps(guest).into_iter().map(Ok))
        .try_for_each(async |step| match ran(&step).await {
            Err(failure) if matches!(guest, Guest::Made { running: true, edits: Some(_) }) && step.first() == Some(&"edit") => match ran(&START).await {
                Ok(()) => Err(failure),
                Err(restore) => Err(DockerError::GuestRecovery { failure: Box::new(failure), restore: Box::new(restore) }),
            },
            outcome => outcome,
        })
        .await
}

fn limactl(home: &Path, path: &OsStr) -> Result<Command, DockerError> {
    let bin = kept(EngineHome::User(home), Own::In(Subfolder::Bin));
    let mut command = Command::new(kept(EngineHome::User(home), Own::Limactl));
    command
        .env("LIMA_HOME", kept(EngineHome::User(home), Own::In(Subfolder::Lima)))
        .env("PATH", env::join_paths(iter::chain([bin.clone()], env::split_paths(path))).map_err(|source| DockerError::InvalidSearchPath { path: bin, source })?)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    Ok(command)
}

fn ended(command: &Command, status: ExitStatus) -> Result<(), DockerError> { status.success().ok_or_else(|| DockerError::ended(format!("{:?}", command.as_std()), status, &[])) }
