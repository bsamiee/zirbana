//! Docker on a Linux computer (decisions 203 and 204).
//!
//! Docker's own install script runs where the socket is absent, the user joins group `docker`, and the engine runs again under `sg docker`
//! where the socket refuses a process whose login predates that group.

use core::iter;
use core::num::ParseIntError;
use std::env;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, IsTerminal as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::{self, ExitStatus};

use rustix::process::{Gid, getegid, getgroups, getuid};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::net::UnixStream;
use tokio::process::Command;

use crate::fetch::{self, fetched};

/// Docker's install script at commit `8ad27bd` of `docker/docker-install`, of 2026-11-06.
pub const SCRIPT: &str = "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh";

/// SHA-256 of the bytes of [`SCRIPT`].
pub const SCRIPT_SHA256: &str = "77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d";

/// The group that holds Docker's socket, as `docker.socket` names it.
const GROUP: &str = "docker";

/// What keeps the engine from Docker on Linux.
#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("could not fetch Docker's install script")]
    Fetch(#[from] fetch::Unfetched),
    /// A step of the install, `sudo -n` among them where no terminal can take a password.
    #[error("{command} ended with {status}")]
    Ended { command: String, status: ExitStatus },
    #[error("could not reach `{}`", socket.display())]
    Unreached { socket: PathBuf, source: Closed },
    #[error("user id {uid} of this process names no user of `/etc/passwd`")]
    Nameless { uid: u32 },
    #[error("`/etc/group` names group `{GROUP}` by an id that is no number")]
    Group(#[from] ParseIntError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Why Docker's socket refuses the engine.
#[derive(Debug, thiserror::Error)]
pub enum Closed {
    #[error("group `{GROUP}` does not list user `{user}`: `sudo usermod -aG {GROUP} {user}` adds it")]
    Unlisted { user: String },
    /// The engine already runs under the group, once run again under `sg` (decision 204).
    #[error("it refuses this process, which holds group `{GROUP}`")]
    Held,
    /// The socket exists with no daemon behind it (`docs/research/phase-05-plan.md` section 04.5, row 02).
    #[error("no daemon answers it: `sudo systemctl enable --now docker.socket` starts Docker")]
    Stopped,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The two steps that install Docker from the script at `script` at the Engine release the engine pins and add `user` to group `docker`.
///
/// Each runs under `sudo` of its own, which share sudo's timestamp, so one password serves both, and under `sudo -n` where no terminal can take
/// a password, so a refusal ends its step (`docs/research/phase-05-plan.md` section 04.5, row 04). The script leaves Docker's package repository,
/// so a later system upgrade raises Docker (decision 203).
#[must_use]
pub fn installing(script: &Path, user: &str, terminal: bool) -> [Command; 2] {
    let sudo = |words: [&OsStr; 4]| {
        let mut step = Command::new("sudo");
        step.args((!terminal).then_some("-n")).args(words);
        step
    };
    [sudo(["sh".as_ref(), script.as_os_str(), "--version".as_ref(), "29.10.0".as_ref()]), sudo(["usermod".as_ref(), "-aG".as_ref(), GROUP.as_ref(), user.as_ref()])]
}

/// The command that runs `invocation`, a program and its arguments, again under `sg docker`.
///
/// It runs where `socket` refused this process, `groups`, the text of `/etc/group`, lists `user` in group `docker`, and `held`, the ids of this
/// process's groups, lacks that group's id.
///
/// A process keeps the groups its login gave it, and `sg -c` hands one line to `/bin/sh -c`, so each word stands in single quotes with each `'`
/// in it written `'\''`, behind `exec`, which makes that shell the program (decision 204). A process run so holds the group, and a refusal of
/// it ends the engine, so it runs again once.
pub fn regrouped(socket: &Path, groups: &str, user: &str, held: &[u32], invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<process::Command, AccessError> {
    let found = groups.lines().find_map(|line| match line.split(':').collect::<Vec<_>>()[..] {
        [GROUP, _, id, members] if members.split(',').any(|member| member == user) => Some(id.parse::<u32>()),
        _ => None,
    });
    let closed = |source| AccessError::Unreached { socket: socket.to_owned(), source };
    match found.transpose()? {
        None => Err(closed(Closed::Unlisted { user: user.to_owned() })),
        Some(id) if held.contains(&id) => Err(closed(Closed::Held)),
        Some(_) => {
            let line = invocation.into_iter().fold(b"exec".to_vec(), |mut line, word| {
                line.extend(b" '");
                line.extend(word.as_ref().as_bytes().split(|byte| *byte == b'\'').collect::<Vec<_>>().join(&b"'\\''"[..]));
                line.push(b'\'');
                line
            });
            let mut again = process::Command::new("sg");
            again.args([GROUP.as_ref(), "-c".as_ref(), OsString::from_vec(line).as_os_str()]);
            Ok(again)
        }
    }
}

/// Reaches Docker at `socket` on Linux, and gives the command that runs this program again where its process lacks group `docker`.
///
/// Docker's script installs Docker where the socket is absent, and `arguments` follow this program in the command [`regrouped`] gives.
pub async fn accessed(socket: &Path, arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Option<process::Command>, AccessError> {
    let user = async || {
        let uid = getuid().as_raw();
        let passwd = fs_err::tokio::read_to_string("/etc/passwd").await?;
        let found = passwd.lines().find_map(|line| match line.split(':').collect::<Vec<_>>()[..] {
            [name, _, id, ..] if id.parse() == Ok(uid) => Some(name.to_owned()),
            _ => None,
        });
        found.ok_or(AccessError::Nameless { uid })
    };
    let connected = match UnixStream::connect(socket).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => {
            let (user, script) = (user().await?, NamedTempFile::new()?);
            fetched(SCRIPT, SCRIPT_SHA256, &mut File::from_std(script.reopen()?)).await?;
            for mut step in installing(script.path(), &user, io::stdin().is_terminal()) {
                let status = step.status().await?;
                status.success().ok_or_else(|| AccessError::Ended { command: format!("{:?}", step.as_std()), status })?;
            }
            UnixStream::connect(socket).await
        }
        connected => connected,
    };
    match connected.map_err(|source| (source.kind(), source)) {
        Ok(_) => Ok(None),
        Err((ErrorKind::PermissionDenied, _)) => {
            let (user, groups) = (user().await?, fs_err::tokio::read_to_string("/etc/group").await?);
            let held = iter::once(getegid()).chain(getgroups().map_err(io::Error::from)?).map(Gid::as_raw).collect::<Vec<_>>();
            let invocation = iter::once(env::current_exe()?.into_os_string()).chain(arguments.into_iter().map(|word| word.as_ref().to_owned()));
            regrouped(socket, &groups, &user, &held, invocation).map(Some)
        }
        Err((kind, source)) => Err(AccessError::Unreached { socket: socket.to_owned(), source: if kind == ErrorKind::ConnectionRefused { Closed::Stopped } else { source.into() } }),
    }
}
