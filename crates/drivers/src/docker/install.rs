//! Docker on a Linux computer (decisions 203 and 204).
//!
//! Docker's own install script runs where the socket is absent, the user joins group `docker`, and the engine runs again under `sg docker`
//! where the socket refuses a process whose login predates that group.

use core::iter;
use std::env;
use std::ffi::OsStr;
use std::io::{self, ErrorKind, IsTerminal as _};
use std::path::{Path, PathBuf};
use std::process::{self, ExitStatus};

use rustix::process::{Gid, getegid, getgroups, getuid};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_planner::access::{self, SCRIPT, SCRIPT_SHA256, Unregrouped, installing, regrouped};

use crate::fetch::{self, fetched};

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
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Why Docker's socket refuses the engine.
#[derive(Debug, thiserror::Error)]
pub enum Closed {
    #[error(transparent)]
    Regrouped(#[from] Unregrouped),
    /// The socket exists with no daemon behind it (decision 417).
    #[error("no daemon answers it: `sudo systemctl enable --now docker.socket` starts Docker")]
    Stopped,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Reaches Docker at `socket` on Linux, and gives the command that runs this program again where its process lacks group `docker`.
///
/// Docker's script, fetched at its pin with its hash checked, installs Docker where the socket is absent, each step under `sudo` and under `sudo
/// -n` where no terminal can take a password, and `arguments` follow this program in the command `regrouped` gives.
pub async fn accessed(socket: &Path, arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Option<process::Command>, AccessError> {
    let user = async || {
        let uid = getuid().as_raw();
        let passwd = fs_err::tokio::read_to_string("/etc/passwd").await?;
        access::user(&passwd, uid).map(str::to_owned).ok_or(AccessError::Nameless { uid })
    };
    let connected = match UnixStream::connect(socket).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => {
            let (user, script) = (user().await?, NamedTempFile::new()?);
            fetched(SCRIPT, SCRIPT_SHA256, &mut File::from_std(script.reopen()?)).await?;
            for words in installing(script.path(), &user, io::stdin().is_terminal()) {
                let mut step = Command::new("sudo");
                let status = step.args(words).status().await?;
                status.success().ok_or_else(|| AccessError::Ended { command: format!("{:?}", step.as_std()), status })?;
            }
            UnixStream::connect(socket).await
        }
        connected => connected,
    };
    let unreached = |source| AccessError::Unreached { socket: socket.to_owned(), source };
    match connected.map_err(|source| (source.kind(), source)) {
        Ok(_) => Ok(None),
        Err((ErrorKind::PermissionDenied, _)) => {
            let (user, groups) = (user().await?, fs_err::tokio::read_to_string("/etc/group").await?);
            let held = iter::once(getegid()).chain(getgroups().map_err(io::Error::from)?).map(Gid::as_raw).collect::<Vec<_>>();
            let invocation = iter::once(env::current_exe()?.into_os_string()).chain(arguments.into_iter().map(|word| word.as_ref().to_owned()));
            let [program, words @ ..] = regrouped(&groups, &user, &held, invocation).map_err(|refused| unreached(refused.into()))?;
            let mut again = process::Command::new(program);
            again.args(words);
            Ok(Some(again))
        }
        Err((ErrorKind::ConnectionRefused, _)) => Err(unreached(Closed::Stopped)),
        Err((_, source)) => Err(unreached(source.into())),
    }
}
