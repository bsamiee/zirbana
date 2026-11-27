use core::iter;
use std::ffi::OsStr;
use std::io::{self, ErrorKind, IsTerminal as _};
use std::path::Path;
use std::{env, process};

use rustix::process::{Gid, getegid, getgroups, getuid};
use tempfile::NamedTempFile;
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_planner::docker::access::{SCRIPT, SCRIPT_SHA256, installing, login, regrouped};

use super::DriverError;
use crate::fetch::fetched;

pub async fn accessed(socket: &Path, arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Option<process::Command>, DriverError> {
    let user = async || {
        let uid = getuid().as_raw();
        let passwd = fs_err::tokio::read_to_string("/etc/passwd").await?;
        login(&passwd, uid).ok_or(DriverError::Nameless { uid })
    };
    let connected = match UnixStream::connect(socket).await {
        Err(absent) if absent.kind() == ErrorKind::NotFound => {
            let (user, script) = (user().await?, NamedTempFile::new()?);
            fetched(SCRIPT, SCRIPT_SHA256, &mut fs_err::tokio::File::from_std(fs_err::File::from_parts(script.reopen()?, script.path()))).await?;
            for command in installing(script.path(), &user, io::stdin().is_terminal()) {
                let (program, words) = command.split_first();
                let mut step = Command::new(program);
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
            let [program, words @ ..] = regrouped(&groups, &user, &held, invocation).map_err(|source| DriverError::Refused { socket: socket.to_owned(), source: Box::new(source) })?;
            let mut again = process::Command::new(program);
            again.args(words);
            Ok(Some(again))
        }
        Err(refused) if refused.kind() == ErrorKind::ConnectionRefused => Err(DriverError::Stopped { socket: socket.to_owned() }),
        Err(source) => Err(DriverError::Unreached { socket: socket.to_owned(), source }),
    }
}
