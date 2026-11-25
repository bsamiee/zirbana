//! The guest a Mac runs Docker in, under Lima alone.
//!
//! The file Lima makes the guest from, what the guest needs from what the driver saw of it, the commands of `limactl` that carry that out, the
//! launchd agent of `start: 'login'`, and the file a program's pin names for an architecture.

use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use nonempty_collections::{IntoIteratorExt as _, NEVec, NonEmptyIterator};
use serde::Deserialize;
use serde_json::json;
use zirbana_document::{CommandLine, Daemon, Docker, Program, Scope};
use zirbana_resolver::Keep;
use zirbana_types::{Id, Name, Os, Restart, Size, Start, read};

use crate::access::RELEASE;
use crate::folder::{Own, kept};
use crate::supervisor::path;

/// The engine's guest, under Lima's home of the engine's folder (decision 205).
pub const NAME: &str = "zirbana";

/// The arguments of `limactl` that print the engine's guest as one JSON object, running or stopped (decision 210).
pub const LISTED: [&str; 3] = ["list", "--json", NAME];

/// What the guest needs to run at its stated size and the release the engine pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guest {
    /// None was made, so it is made from the engine's file, read from standard input, and started (decision 208).
    Make,
    /// One was made, running or not, and where `edits` holds the expressions of `limactl edit --set` its file differs by, it is started again
    /// with them, stopped first where it runs (decisions 210, 429, and 440), and otherwise started where it is not running.
    Made { running: bool, edits: Option<NEVec<String>> },
}

/// Why the guest of a Mac is not planned.
#[derive(Debug, thiserror::Error)]
pub enum Unplanned {
    /// Lima refuses a guest whose `ssh.sock` with 17 spare bytes reaches the 104 bytes of a socket's path on macOS, its home read through its links
    /// first (decision 205).
    #[error("home `{}` is {bytes} bytes, past the {longest} bytes Lima's guest sockets under `~/.zirbana/lima` allow", home.display())]
    Home { home: PathBuf, bytes: usize, longest: usize },
    /// `limactl list --json zirbana` printed what is no listing of one guest.
    #[error("Lima listed the engine's guest in a form the engine cannot read")]
    Listed(#[from] serde_path_to_error::Error<serde_json::Error>),
}

/// The file Lima makes the engine's guest from, as JSON, which Lima reads as YAML (decisions 203, 207, 256, 416, and 516).
///
/// It states each size of `docker` as stated, else the Mac's `processors` and half its `memory` (decision 427), memory as bytes rounded down to a
/// whole MiB and never below one (decision 426), `vz`, Debian 13's `genericcloud` image at its digest for each architecture, no containerd, Docker's
/// install `script` placed by a `data` provision and run by a `system` provision on each boot where `docker-ce` is at another release than
/// `param.release`, `docker.socket` owned by the guest's user, `host.docker.internal` resolved to the Mac, and Docker's socket forwarded to
/// `sock/docker.sock` of the guest's folder. It states no mount, no disk but Lima's 100 GiB, and no Rosetta.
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

/// What the guest needs for a command that `needs` Docker or not, and none where the command leaves the guest as it is.
///
/// `listing` holds the bytes `limactl list --json zirbana` printed of a guest made, and `home` the Mac user's home read through its links. A
/// guest is made where none was (decision 208), and edited where a stated `cpus` or `memory`, or the release the engine pins, differs from what
/// Lima lists, running or stopped, memory compared as the bytes `file` gives (decisions 210, 426, and 429). A command that needs no Docker leaves
/// a guest that does not run, made or not, since nothing starts it but a command that needs Docker (decision 208), and a guest it acts on under
/// a home Lima would refuse is refused (decision 205).
pub fn guest(docker: &Docker, home: &Path, listing: Option<&[u8]>, needs: bool) -> Result<Option<Guest>, Unplanned> {
    /// What `limactl list --json` prints of a guest that the plan reads (`pkg/limatype/lima_instance.go:26-51` at v2.3.0).
    #[derive(Deserialize)]
    struct Listed {
        status: Status,
        cpus: u16,
        memory: u64,
        param: Param,
    }
    /// The variables of the guest's file.
    #[derive(Deserialize)]
    struct Param {
        release: String,
    }
    /// A guest's state as Lima lists it on a Mac, where one being made is no listing the plan reads.
    #[derive(Deserialize)]
    enum Status {
        Running,
        Stopped,
        /// What an unclean end of its host agent leaves, which `limactl start` recovers from before it starts the guest
        /// (`cmd/limactl/start.go:595-621`).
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
    // `sun_path` holds 104 bytes with its NUL, of which Lima keeps 17 spare (`pkg/instance/create.go:41-46`).
    let socket = kept(Scope::User, home, Own::Folder).join("lima").join(NAME).join("ssh.sock");
    let (length, longest) = (home.as_os_str().len(), 104 - 1 - 17 - (socket.as_os_str().len() - home.as_os_str().len()));
    (length <= longest).ok_or_else(|| Unplanned::Home { home: home.to_owned(), bytes: length, longest })?;
    Ok(Some(guest))
}

/// The commands of `limactl` that carry out what the guest needs, in order, each the arguments after the program, none reading a terminal.
///
/// A guest edited is stopped first where it runs, since `limactl edit` refuses a running one, and started once its file is edited (decision
/// 440).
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

/// The daemon of the launchd agent that keeps the guest running where `docker` of `local` states `start: 'login'`, for the user whose home is
/// `home`, a job of the engine's own named `zirbana.lima` (decision 209).
///
/// Its job runs the engine's `limactl start --tty=false zirbana` at login and after each exit, under the engine's `LIMA_HOME` and with its `bin/`
/// first on `PATH`, so Lima's host agent holds the guest in a process group of its own. A home that is no UTF-8 fails, since the job's file is
/// text.
pub fn agent(home: &Path) -> io::Result<Daemon<Keep, Scope>> {
    let folder = kept(Scope::User, home, Own::Folder);
    let folder = folder.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the engine's folder is no UTF-8"))?;
    Ok(Daemon {
        id: Id { name: Name::try_new("lima").map_err(io::Error::other)? },
        command: CommandLine { program: Program::Absolute(format!("{folder}/bin/limactl")), arguments: ["start", "--tty=false", NAME].map(str::to_owned).into() },
        scope: Scope::User,
        env: BTreeMap::from([("LIMA_HOME".to_owned(), format!("{folder}/lima")), ("PATH".to_owned(), format!("{folder}/bin:{}", path(Os::Macos)))]),
        keep: Keep { start: Start::Login, restart: Restart::Always, .. },
        on: None,
        ..
    })
}

/// The URL and the SHA-256 of the file `pin` names for `arch`, as Rust names an architecture, a pin holding one row of the three per
/// architecture (decision 413).
#[must_use]
pub fn pinned<'pin>(pin: &'pin str, arch: &str) -> Option<(&'pin str, &'pin str)> {
    pin.lines().map(str::split_ascii_whitespace).find_map(|mut words| match (words.next_chunk().ok()?, words.next()) {
        ([named, url, sha256], None) if named == arch => Some((url, sha256)),
        ([_, _, _], _) => None,
    })
}

/// Bytes rounded down to a whole MiB and never below one, since Apple's Virtualization framework refuses a memory of no whole MiB (decision 426).
fn whole(bytes: u64) -> u64 { (bytes >> 20).max(1) << 20 }
