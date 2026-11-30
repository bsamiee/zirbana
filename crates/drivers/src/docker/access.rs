use core::iter;
use std::io::{self, ErrorKind, IsTerminal as _};
use std::path::Path;
use std::{env, process};

use rustix::process::{Gid, getegid, getgroups, getuid};
use tokio::net::UnixStream;
use tokio::process::Command;
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_planner::docker::access::{SCRIPT, SCRIPT_SHA256, installing, login, regrouped};
use zirbana_store::client;

use crate::DriverError;
use crate::fetch::{Packed, installed};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn accessed(home: &Path, socket: &Path) -> Result<Option<process::Command>, DriverError> {
    let user = async || {
        let uid = getuid().as_raw();
        let passwd = fs_err::tokio::read_to_string("/etc/passwd").await?;
        login(&passwd, uid).ok_or(DriverError::Nameless { uid })
    };
    let unit = async || -> Result<bool, DriverError> {
        let mut cat = Command::new("systemctl");
        cat.args(["cat", "docker.socket"]);
        let command = zirbana_ssh::spelled(cat.as_std());
        match cat.output().await {
            Ok(found) if found.status.success() => Ok(true),
            Ok(unfound) if unfound.status.code() == Some(1) => Ok(false),
            Ok(output) => Err(DriverError::ended(command, output.status, &output.stderr)),
            Err(absent) if absent.kind() == ErrorKind::NotFound => Ok(false),
            Err(source) => Err(DriverError::Unrun { command, source }),
        }
    };
    let first = UnixStream::connect(socket).await;
    let connected = if first.as_ref().is_err_and(|absent| absent.kind() == ErrorKind::NotFound) && !unit().await? {
        let (script, account) = (kept(EngineHome::User(home), Own::Install), user().await?);
        installed(&client()?, SCRIPT, SCRIPT_SHA256, Packed::File { program: script.clone() }).await?;
        for step in installing(&script, &account, io::stdin().is_terminal()) {
            let (program, words) = step.split_first();
            let mut run = Command::new(program);
            run.args(words);
            let command = zirbana_ssh::spelled(run.as_std());
            let status = run.status().await.map_err(|source| DriverError::Unrun { command: command.clone(), source })?;
            status.success().ok_or_else(|| DriverError::ended(command, status, &[]))?;
        }
        UnixStream::connect(socket).await
    } else {
        first
    };
    match connected {
        Ok(_) => Ok(None),
        Err(refused) if refused.kind() == ErrorKind::PermissionDenied => {
            let (account, groups) = (user().await?, fs_err::tokio::read_to_string("/etc/group").await?);
            let held = iter::chain([getegid()], getgroups().map_err(io::Error::from)?).map(Gid::as_raw).collect::<Vec<_>>();
            #[expect(clippy::disallowed_methods, reason = "A run again under `sg` takes every argument and the `PATH` this process was given, which no parser writes back")]
            let (invocation, path) = (iter::chain([env::current_exe()?.into_os_string()], env::args_os().skip(1)), env::var_os("PATH"));
            let again = regrouped(&groups, &account, &held, path.as_deref(), invocation).map_err(|source| DriverError::Denied { socket: socket.to_owned(), source: Box::new(source) })?;
            Ok(Some(again))
        }
        Err(stopped) if matches!(stopped.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => Err(DriverError::Stopped { socket: socket.to_owned() }),
        Err(source) => Err(DriverError::Unreached { socket: socket.to_owned(), source }),
    }
}
