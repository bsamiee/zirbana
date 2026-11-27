use core::iter;
use std::env::{self, JoinPathsError};
use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};

use bollard::query_parameters::ListContainersOptions;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::task;
use zirbana_planner::docker::access::{SCRIPT, SCRIPT_SHA256};
use zirbana_planner::docker::guest::{Guest, LISTED, steps};
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_types::Scope;

use super::{Docker, DriverError};
use crate::fetch::{Packed, Unfetched, installed};

pub const LIMA: (&str, &str) = cfg_select! {
    target_arch = "aarch64" => ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-arm64.tar.gz", "b7af444bd8f91d3c307477e562f2cf3bd7595d62b9429185e4fa841563578cfc"),
    target_arch = "x86_64" => ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-x86_64.tar.gz", "d58bc7d6b8158d638720d8c8fdb17eb58527dfead6a29a5b60f48a35ee4a65a6"),
};

#[derive(Debug, thiserror::Error)]
pub enum Unmet {
    #[error("could not fetch a program the guest needs")]
    Fetch(#[from] Unfetched),
    #[error("`limactl {command}` ended with {status}")]
    Ended { command: String, status: ExitStatus },
    #[error("the engine's folder holds `:`, which `PATH` cannot")]
    Path(#[from] JoinPathsError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

pub async fn locked(home: &Path) -> io::Result<fs_err::File> {
    fs_err::tokio::create_dir_all(kept(Scope::User, home, Own::In(Subfolder::Lima))).await?;
    let file = fs_err::tokio::OpenOptions::new().write(true).create(true).truncate(false).open(kept(Scope::User, home, Own::GuestLock)).await?.into_std().await;
    task::spawn_blocking(move || file.lock().map(|()| file)).await?
}

pub async fn observed(home: &Path, path: &OsStr) -> Result<Option<Vec<u8>>, Unmet> {
    for own in [Own::Limactl, Own::Guest] {
        if !fs_err::tokio::try_exists(kept(Scope::User, home, own)).await? {
            return Ok(None);
        }
    }
    let output = limactl(home, path)?.args(LISTED).output().await?;
    output.status.success().ok_or_else(|| Unmet::Ended { command: LISTED.join(" "), status: output.status })?;
    Ok(Some(output.stdout))
}

pub async fn running(docker: &Docker) -> Result<Vec<String>, DriverError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    Ok(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect())
}

pub async fn prepared(home: &Path) -> Result<String, Unmet> {
    let ((url, sha256), script) = (LIMA, kept(Scope::User, home, Own::Install));
    fs_err::tokio::create_dir_all(kept(Scope::User, home, Own::In(Subfolder::Lima))).await?;
    installed(url, sha256, &kept(Scope::User, home, Own::Limactl), Packed::Whole { member: "./bin/limactl", root: &kept(Scope::User, home, Own::Folder) }).await?;
    installed(SCRIPT, SCRIPT_SHA256, &script, Packed::Bare).await?;
    Ok(fs_err::tokio::read_to_string(script).await?)
}

pub async fn carried(guest: &Guest, file: &str, home: &Path, path: &OsStr) -> Result<(), Unmet> {
    let file = match guest {
        Guest::Make => Some(file),
        Guest::Made { running: _, edits: _ } => None,
    };
    for step in steps(guest) {
        let mut command = limactl(home, path)?;
        let mut child = command.args(&step).stdin(if file.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(io::stderr()).spawn()?;
        if let (Some(file), Some(mut input)) = (file, child.stdin.take()) {
            input.write_all(file.as_bytes()).await?;
        }
        let status = child.wait().await?;
        status.success().ok_or_else(|| Unmet::Ended { command: step.join(" "), status })?;
    }
    Ok(())
}

fn limactl(home: &Path, path: &OsStr) -> Result<Command, JoinPathsError> {
    let bin = kept(Scope::User, home, Own::In(Subfolder::Bin));
    let mut command = Command::new(kept(Scope::User, home, Own::Limactl));
    command.env("LIMA_HOME", kept(Scope::User, home, Own::In(Subfolder::Lima))).env("PATH", env::join_paths(iter::once(bin).chain(env::split_paths(path)))?).stdin(Stdio::null());
    Ok(command)
}
