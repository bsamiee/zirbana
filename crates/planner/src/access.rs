//! How the engine reaches Docker on this computer (`docs/DESIGN.md` section 07.1).
//!
//! Its socket by system, an older daemon's refusal told apart, Docker's install script at its pinned commit and release, on Linux and in a Mac's
//! guest, and the engine run again under group `docker` (decisions 200, 203, 204, and 396).

use core::iter;
use core::num::ParseIntError;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use shlex::QuoteError;
use zirbana_resolver::Os;

use crate::guest::NAME;

/// Docker's install script at commit `8ad27bd` of `docker/docker-install`, of 2026-11-06.
pub const SCRIPT: &str = "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh";

/// SHA-256 of the bytes of [`SCRIPT`].
pub const SCRIPT_SHA256: &str = "77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d";

/// The Docker Engine release the script installs.
pub const RELEASE: &str = "29.10.1";

/// The group that holds Docker's socket, as `docker.socket` names it.
const GROUP: &str = "docker";

/// Why a process Docker's socket refused is not run again under group `docker`.
#[derive(Debug, thiserror::Error)]
pub enum Unregrouped {
    #[error("group `{GROUP}` does not list user `{user}`: `sudo usermod -aG {GROUP} {user}` adds it")]
    Unlisted { user: String },
    /// The process holds the group already, as it does once run again (decision 204).
    #[error("it refuses this process, which holds group `{GROUP}`")]
    Held,
    #[error("`/etc/group` names group `{GROUP}` by an id that is no number")]
    Group(#[from] ParseIntError),
    /// A word of the invocation holds a NUL byte, which no word of a shell holds.
    #[error("a word of the command to run again holds a NUL byte")]
    Nul(#[from] QuoteError),
}

/// The socket of this computer's Docker: the one the engine's guest forwards to `lima/zirbana/sock/docker.sock` of the engine's `folder` on a Mac
/// (decision 396), and the system's rootful daemon on Linux.
#[must_use]
pub fn endpoint(os: Os, folder: &Path) -> PathBuf {
    match os {
        Os::Macos => folder.join("lima").join(NAME).join("sock/docker.sock"),
        Os::Linux => PathBuf::from("/var/run/docker.sock"),
    }
}

/// Whether Docker refused the engine as a daemon older than the API version it names.
///
/// The refusal is status 400 with the words moby writes (`daemon/server/middleware/version.go`), since the engine writes no version check of its
/// own (decision 200).
#[must_use]
pub fn outdated(status: u16, message: &str) -> bool { status == 400 && message.starts_with("client version ") && message.contains(" is too new") }

/// The name `passwd`, the text of `/etc/passwd`, holds for user id `uid`, its third field.
#[must_use]
pub fn user(passwd: &str, uid: u32) -> Option<&str> {
    passwd.lines().find_map(|line| match line.split(':').next_chunk().ok()? {
        [name, _, id] if id.parse() == Ok(uid) => Some(name),
        [_, _, _] => None,
    })
}

/// The arguments of `sudo` for each of the two steps that install Docker from the script at `script` at the release the engine pins and add
/// `user` to group `docker`.
///
/// The steps share sudo's timestamp, so one password serves both, and take `-n` where no `terminal` can take a password, so a refusal ends its step
/// (decision 418). The script leaves Docker's package repository, so a later system upgrade raises Docker (decision 203).
#[must_use]
pub fn installing<'step>(script: &'step Path, user: &'step str, terminal: bool) -> [Vec<&'step OsStr>; 2] {
    let prompt = (!terminal).then_some(OsStr::new("-n"));
    let install = [OsStr::new("sh"), script.as_os_str(), OsStr::new("--version"), OsStr::new(RELEASE)];
    let join = [OsStr::new("usermod"), OsStr::new("-aG"), OsStr::new(GROUP), OsStr::new(user)];
    [install, join].map(|step| iter::chain(prompt, step).collect())
}

/// The command, program first, that runs `invocation`, a program and its arguments, again under `sg docker`.
///
/// It runs where `groups`, the text of `/etc/group`, lists `user` in group `docker` and `held`, the ids of the process's groups, lacks that group's
/// id. A process keeps the groups its login gave it, and `sg -c` hands one line to `/bin/sh -c`, so each word stands as `shlex` quotes it for a
/// POSIX shell, behind `exec`, which makes that shell the program (decision 204). A process run so holds the group, so it runs again once.
pub fn regrouped(groups: &str, user: &str, held: &[u32], invocation: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<[OsString; 4], Unregrouped> {
    let found = groups.lines().find_map(|line| match line.split(':').next_chunk().ok()? {
        [GROUP, _, id, members] if members.split(',').any(|member| member == user) => Some(id.parse::<u32>()),
        [_, _, _, _] => None,
    });
    match found.transpose()? {
        None => Err(Unregrouped::Unlisted { user: user.to_owned() }),
        Some(id) if held.contains(&id) => Err(Unregrouped::Held),
        Some(_) => {
            let words = invocation.into_iter().collect::<Vec<_>>();
            let line = shlex::bytes::try_join(iter::once(b"exec".as_slice()).chain(words.iter().map(|word| word.as_ref().as_bytes())))?;
            Ok([OsString::from("sg"), OsString::from(GROUP), OsString::from("-c"), OsString::from_vec(line)])
        }
    }
}
