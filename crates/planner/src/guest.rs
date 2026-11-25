//! The guest a Mac runs Docker in, under Lima alone.
//!
//! The file Lima makes the guest from, what the guest needs from what the driver saw of it, the commands of `limactl` that carry that out, the
//! launchd agent of `start: 'login'`, and the file a program's pin names for an architecture.

use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::json;
use zirbana_document::{CommandLine, Daemon, Docker, Program, Scope};
use zirbana_resolver::Keep;
use zirbana_types::{Id, Name, Restart, Size, Start};

use crate::access::RELEASE;
use crate::supervisor::{Own, kept};

/// The engine's guest, under Lima's home of the engine's folder (decision 205).
pub const NAME: &str = "zirbana";

/// The arguments of `limactl` that print the engine's guest as one JSON object, running or stopped (decision 210).
pub const LISTED: [&str; 3] = ["list", "--json", NAME];

/// What the driver saw of the guest.
#[derive(Debug, PartialEq, Eq)]
pub enum Observed {
    /// No guest was made: the engine's folder holds no `limactl` or no guest under Lima's home.
    Absent,
    /// A guest was made, and `limactl list --json zirbana` printed these bytes of it.
    Listed(Vec<u8>),
}

/// What the guest needs to run at its stated size and the release the engine pins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Guest {
    /// None was made, so it is made from the engine's file, read from standard input, and started (decision 208).
    Make,
    /// It is stopped at what its file states, and started.
    Start,
    Unchanged,
    /// Its file is edited by these expressions of `limactl edit --set` and the guest started again, stopped first where it runs (decisions 210,
    /// 429, and 440).
    Restart {
        running: bool,
        edits: Vec<String>,
    },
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

/// What the guest needs, from what the driver saw of it, for the Mac whose user's home, read through its links, is `home`.
///
/// A home whose guest Lima would refuse is refused first (decision 205). A guest is made where none was (decision 208), and restarted where a
/// stated `cpus` or `memory`, or the release the engine pins, differs from what Lima lists, running or stopped, memory compared as the bytes
/// `file` gives (decisions 210, 426, and 429).
pub fn guest(docker: &Docker, home: &Path, observed: &Observed) -> Result<Guest, Unplanned> {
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
    /// A guest's state as Lima lists it, where a guest broken or being made is no listing the plan reads.
    #[derive(Deserialize)]
    enum Status {
        Running,
        Stopped,
    }
    // `sun_path` holds 104 bytes with its NUL, of which Lima keeps 17 spare (`pkg/instance/create.go:41-46`).
    let socket = kept(Scope::User, home, Own::Folder).join("lima").join(NAME).join("ssh.sock");
    let (length, longest) = (home.as_os_str().len(), 104 - 1 - 17 - (socket.as_os_str().len() - home.as_os_str().len()));
    (length <= longest).ok_or_else(|| Unplanned::Home { home: home.to_owned(), bytes: length, longest })?;
    let Observed::Listed(listing) = observed else { return Ok(Guest::Make) };
    let Listed { status, cpus: listed, memory: held, param: Param { release } } = zirbana_document::read(listing)?;
    let Docker { cpus, memory, start: _ } = docker;
    let edits = [
        cpus.filter(|cpus| cpus.get() != listed).map(|cpus| format!(".cpus = {cpus}")),
        memory.map(|Size(stated)| stated.get()).map(whole).filter(|bytes| *bytes != held).map(|bytes| format!(".memory = \"{bytes}\"")),
        (release != RELEASE).then(|| format!(".param.release = \"{RELEASE}\"")),
    ];
    let edits = edits.into_iter().flatten().collect::<Vec<_>>();
    Ok(match (status, edits.is_empty()) {
        (Status::Running, true) => Guest::Unchanged,
        (Status::Stopped, true) => Guest::Start,
        (Status::Running, false) => Guest::Restart { running: true, edits },
        (Status::Stopped, false) => Guest::Restart { running: false, edits },
    })
}

/// The commands of `limactl` that carry out what the guest needs, in order, each the arguments after the program, none reading a terminal.
///
/// A restart stops a running guest first, since `limactl edit` refuses one, and starts it once its file is edited (decision 440).
#[must_use]
pub fn steps(guest: &Guest) -> Vec<Vec<String>> {
    let start = || ["start", "--tty=false", NAME].map(str::to_owned).into();
    match guest {
        Guest::Make => vec![["start", "--name", NAME, "--tty=false", "-"].map(str::to_owned).into()],
        Guest::Start => vec![start()],
        Guest::Unchanged => Vec::new(),
        Guest::Restart { running, edits } => {
            let edit = ["edit", "--tty=false"].into_iter().map(str::to_owned).chain(edits.iter().flat_map(|edit| ["--set".to_owned(), edit.clone()])).chain([NAME.to_owned()]);
            iter::chain(running.then(|| ["stop", NAME].map(str::to_owned).into()), [edit.collect(), start()]).collect()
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
    let text = |path: PathBuf| path.into_os_string().into_string().map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "a path of the engine's folder is no UTF-8"));
    Ok(Daemon {
        id: Id { name: Name::try_new("lima").map_err(io::Error::other)? },
        command: CommandLine { program: Program::Absolute(text(folder.join("bin/limactl"))?), arguments: ["start", "--tty=false", NAME].map(str::to_owned).into() },
        scope: Scope::User,
        env: BTreeMap::from([("LIMA_HOME".to_owned(), text(folder.join("lima"))?), ("PATH".to_owned(), format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", text(folder.join("bin"))?))]),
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
const fn whole(bytes: u64) -> u64 { if bytes >> 20 == 0 { 1 << 20 } else { bytes >> 20 << 20 } }
