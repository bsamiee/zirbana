//! Access to Docker on a Linux computer, the driver of `zirbana_planner::access` (decisions 203 and 204).
//!
//! Docker's own install script runs where the socket is absent, the user joins group `docker`, and the engine runs again under `sg docker`
//! where the socket refuses a process whose login predates that group.

use core::iter;
use std::ffi::OsStr;
use std::io::{self, ErrorKind, IsTerminal as _};
use std::path::Path;
use std::{env, process};

use rustix::process::{Gid, getegid, getgroups, getuid};
use tempfile::NamedTempFile;
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_planner::access::{self, SCRIPT, SCRIPT_SHA256, installing, regrouped};

use super::DriverError;
use crate::fetch::fetched;

/// Reaches Docker at `socket` on Linux, and gives the command that runs this program again where its process lacks group `docker`.
///
/// Docker's script, fetched at its pin with its hash checked, installs Docker where the socket is absent, each step under `sudo` and under `sudo
/// -n` where no terminal can take a password, and `arguments` follow this program in the command `regrouped` gives. A socket no daemon listens
/// on is refused by name (decision 417).
pub async fn accessed(socket: &Path, arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Option<process::Command>, DriverError> {
    let user = async || {
        let uid = getuid().as_raw();
        let passwd = fs_err::tokio::read_to_string("/etc/passwd").await?;
        access::user(&passwd, uid).map(str::to_owned).ok_or(DriverError::Nameless { uid })
    };
    let connected = match UnixStream::connect(socket).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => {
            let (user, script) = (user().await?, NamedTempFile::new()?);
            fetched(SCRIPT, SCRIPT_SHA256, &mut fs_err::tokio::File::from_std(fs_err::File::from_parts(script.reopen()?, script.path()))).await?;
            for words in installing(script.path(), &user, io::stdin().is_terminal()) {
                let mut step = Command::new("sudo");
                let status = step.args(words).status().await?;
                status.success().ok_or_else(|| DriverError::Ended { command: format!("{:?}", step.as_std()), status })?;
            }
            UnixStream::connect(socket).await
        }
        connected => connected,
    };
    match connected {
        Ok(_) => Ok(None),
        Err(refused) if refused.kind() == ErrorKind::PermissionDenied => {
            let (user, groups) = (user().await?, fs_err::tokio::read_to_string("/etc/group").await?);
            let held = iter::once(getegid()).chain(getgroups().map_err(io::Error::from)?).map(Gid::as_raw).collect::<Vec<_>>();
            let invocation = iter::once(env::current_exe()?.into_os_string()).chain(arguments.into_iter().map(|word| word.as_ref().to_owned()));
            let [program, words @ ..] = regrouped(&groups, &user, &held, invocation).map_err(|source| DriverError::Refused { socket: socket.to_owned(), source })?;
            let mut again = process::Command::new(program);
            again.args(words);
            Ok(Some(again))
        }
        Err(refused) if refused.kind() == ErrorKind::ConnectionRefused => Err(DriverError::Stopped { socket: socket.to_owned() }),
        Err(source) => Err(DriverError::Unreached { socket: socket.to_owned(), source }),
    }
}
