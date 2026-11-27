use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use nonempty_collections::{IntoIteratorExt as _, NEVec, NonEmptyIterator};
use serde::Deserialize;
use serde_json::json;
use zirbana_document::{CommandLine, Daemon, Docker, Program};
use zirbana_resolver::Keep;
use zirbana_types::{Id, Name, Os, Restart, Scope, Size, Start, read};

use crate::access::RELEASE;
use crate::folder::{Own, kept};
use crate::supervisor::path;

pub const NAME: &str = "zirbana";

pub const LISTED: [&str; 3] = ["list", "--json", NAME];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guest {
    Make,
    Made { running: bool, edits: Option<NEVec<String>> },
}

#[derive(Debug, thiserror::Error)]
pub enum Unplanned {
    #[error("home `{}` is {bytes} bytes, past the {longest} bytes Lima's guest sockets under `~/.zirbana/lima` allow", home.display())]
    Home { home: PathBuf, bytes: usize, longest: usize },
    #[error("Lima listed the engine's guest in a form the engine cannot read")]
    Listed(#[from] serde_path_to_error::Error<serde_json::Error>),
}

#[must_use]
pub fn file(docker: &Docker, processors: NonZero<usize>, memory: NonZero<u64>, script: &str) -> String {
    const INSTALL: &str = "/usr/local/lib/zirbana/install.sh";
    const IMAGES: &str = "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud";
    let Docker { cpus, memory: stated, start: _ } = docker;
    let raise = format!(
        "#!/bin/sh\nset -eu\ncase \"$(dpkg-query -W -f '${{Version}}' docker-ce 2>/dev/null || true)\" in 5:{{{{.Param.release}}}}-*) exit 0 ;; esac\nsh {INSTALL} --version {{{{.Param.release}}}}\n"
    );
    json!({
        "vmType": "vz",
        "images": [
            {
                "location": format!("{IMAGES}-amd64-20261103-2651.qcow2"),
                "arch": "x86_64",
                "digest": "sha512:d25999de0770d4cde1be72c299ba3ad94eac7ea8fd4d18f8cc86c69df69337e2e8a91d64465a9bfd8f2a78c566fcbcb0842eacc91c09efdef72d719d9f13b535",
            },
            {
                "location": format!("{IMAGES}-arm64-20261103-2651.qcow2"),
                "arch": "aarch64",
                "digest": "sha512:5d3ecec46fd29605db4084388a1e2eb82fd19a80202898f962840ea73793261de721e505e3877c829ae86c37fdd2f6c205b0b3b1337a89d0d4b98d9081adc0c2",
            },
        ],
        "cpus": cpus.map_or_else(|| processors.get(), |cpus| cpus.get().into()),
        "memory": whole(stated.map_or(memory.get() / 2, |Size(bytes)| bytes.get())).to_string(),
        "containerd": { "system": false, "user": false },
        "param": { "release": RELEASE },
        "provision": [
            { "mode": "data", "path": INSTALL, "content": script, "permissions": "755" },
            { "mode": "system", "script": raise },
            { "mode": "yq", "path": "/etc/systemd/system/docker.socket.d/override.conf", "format": "ini", "expression": ".Socket.SocketUser=\"{{.User}}\"" },
        ],
        "hostResolver": { "hosts": { "host.docker.internal": "host.lima.internal" } },
        "portForwards": [{ "guestSocket": "/var/run/docker.sock", "hostSocket": "{{.Dir}}/sock/docker.sock" }],
    })
    .to_string()
}

pub fn guest(docker: &Docker, home: &Path, listing: Option<&[u8]>, needs: bool) -> Result<Option<Guest>, Unplanned> {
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
    let guest = match listing {
        None => Guest::Make,
        Some(printed) => {
            let Listed { status, cpus: listed, memory: held, param: Param { release } } = read(printed)?;
            let Docker { cpus, memory, start: _ } = docker;
            let edits = [
                cpus.filter(|cpus| cpus.get() != listed).map(|cpus| format!(".cpus = {cpus}")),
                memory.map(|Size(stated)| whole(stated.into())).filter(|bytes| *bytes != held).map(|bytes| format!(".memory = \"{bytes}\"")),
                (release != RELEASE).then(|| format!(".param.release = \"{RELEASE}\"")),
            ];
            let running = match status {
                Status::Running => true,
                Status::Stopped | Status::Broken => false,
            };
            Guest::Made { running, edits: edits.into_iter().flatten().try_into_nonempty_iter().map(NonEmptyIterator::collect) }
        }
    };
    if !needs && !matches!(guest, Guest::Made { running: true, edits: _ }) {
        return Ok(None);
    }
    let socket = kept(Scope::User, home, Own::Folder).join("lima").join(NAME).join("ssh.sock");
    let (length, longest) = (home.as_os_str().len(), 104 - 1 - 17 - (socket.as_os_str().len() - home.as_os_str().len()));
    (length <= longest).ok_or_else(|| Unplanned::Home { home: home.to_owned(), bytes: length, longest })?;
    Ok(Some(guest))
}

#[must_use]
pub fn steps(guest: &Guest) -> Vec<Vec<&str>> {
    let start = || vec!["start", "--tty=false", NAME];
    match guest {
        Guest::Make => vec![vec!["start", "--name", NAME, "--tty=false", "-"]],
        Guest::Made { running: true, edits: None } => Vec::new(),
        Guest::Made { running: false, edits: None } => vec![start()],
        Guest::Made { running, edits: Some(edits) } => {
            let edit = iter::chain(["edit", "--tty=false"], edits.iter().flat_map(|edit| ["--set", edit.as_str()])).chain([NAME]).collect();
            iter::chain(running.then(|| vec!["stop", NAME]), [edit, start()]).collect()
        }
    }
}

pub fn agent(home: &Path) -> io::Result<Daemon<Keep, Scope>> {
    let folder = kept(Scope::User, home, Own::Folder);
    let folder = folder.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the engine's folder is no UTF-8"))?;
    Ok(Daemon {
        id: Id { name: Name::try_new("lima").map_err(io::Error::other)? },
        command: CommandLine { program: Program::Absolute(format!("{folder}/bin/limactl")), arguments: ["start", "--tty=false", NAME].map(str::to_owned).into() },
        scope: Scope::User,
        env: BTreeMap::from([("LIMA_HOME".to_owned(), format!("{folder}/lima")), ("PATH".to_owned(), format!("{folder}/bin:{}", path(Os::Macos)))]),
        keep: Keep { start: Start::Login, restart: Restart::Always, .. },
        on: (),
        ..
    })
}

fn whole(bytes: u64) -> u64 { (bytes >> 20).max(1) << 20 }
