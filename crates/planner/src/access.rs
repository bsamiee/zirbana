use core::iter;
use core::num::ParseIntError;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

use shlex::QuoteError;
use zirbana_types::Os;

use crate::guest::NAME;

pub const SCRIPT: &str = "https://raw.githubusercontent.com/docker/docker-install/8ad27bd3ac871feabe62f1d926c4067800c1732f/install.sh";

pub const SCRIPT_SHA256: &str = "77f623a9f23857ebc45a50e37696fc406e3a60bda4ef17399444f792ecf8895d";

pub const RELEASE: &str = "29.10.1";

const GROUP: &str = "docker";

#[derive(Debug, thiserror::Error)]
pub enum Unregrouped {
    #[error("group `{GROUP}` does not list user `{user}`: `sudo usermod -aG {GROUP} {user}` adds it")]
    Unlisted { user: String },
    #[error("it refuses this process, which holds group `{GROUP}`")]
    Held,
    #[error("`/etc/group` names group `{GROUP}` by an id that is no number")]
    Group(#[from] ParseIntError),
    #[error("a word of the command to run again holds a NUL byte")]
    Nul(#[from] QuoteError),
}

#[must_use]
pub fn endpoint(os: Os, folder: &Path) -> PathBuf {
    match os {
        Os::Macos => folder.join("lima").join(NAME).join("sock/docker.sock"),
        Os::Linux => PathBuf::from("/var/run/docker.sock"),
    }
}

#[must_use]
pub fn outdated(status: u16, message: &str) -> bool { status == 400 && message.starts_with("client version ") && message.contains(" is too new") }

#[must_use]
pub fn user(passwd: &str, uid: u32) -> Option<&str> {
    passwd.lines().find_map(|line| match line.split(':').next_chunk().ok()? {
        [name, _, id] if id.parse() == Ok(uid) => Some(name),
        [_, _, _] => None,
    })
}

#[must_use]
pub fn installing<'step>(script: &'step Path, user: &'step str, terminal: bool) -> [Vec<&'step OsStr>; 2] {
    let prompt = (!terminal).then_some(OsStr::new("-n"));
    let install = [OsStr::new("sh"), script.as_os_str(), OsStr::new("--version"), OsStr::new(RELEASE)];
    let join = [OsStr::new("usermod"), OsStr::new("-aG"), OsStr::new(GROUP), OsStr::new(user)];
    [install, join].map(|step| iter::chain(prompt, step).collect())
}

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
