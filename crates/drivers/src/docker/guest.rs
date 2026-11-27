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
use zirbana_planner::access::{SCRIPT, SCRIPT_SHA256};
use zirbana_planner::guest::{Guest, LISTED, NAME, steps};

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

pub async fn locked(folder: &Path) -> io::Result<fs_err::File> {
    let lima = folder.join("lima");
    fs_err::tokio::create_dir_all(&lima).await?;
    let file = fs_err::tokio::OpenOptions::new().write(true).create(true).truncate(false).open(lima.join("start.lock")).await?.into_std().await;
    task::spawn_blocking(move || file.lock().map(|()| file)).await?
}

pub async fn observed(folder: &Path, path: &OsStr) -> Result<Option<Vec<u8>>, Unmet> {
    for place in [folder.join("bin/limactl"), folder.join("lima").join(NAME)] {
        if !fs_err::tokio::try_exists(place).await? {
            return Ok(None);
        }
    }
    let output = limactl(folder, path)?.args(LISTED).output().await?;
    output.status.success().ok_or_else(|| Unmet::Ended { command: LISTED.join(" "), status: output.status })?;
    Ok(Some(output.stdout))
}

pub async fn running(docker: &Docker) -> Result<Vec<String>, DriverError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    Ok(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect())
}

pub async fn prepared(folder: &Path) -> Result<String, Unmet> {
    const SCRIPT_AT: &str = "lib/install.sh";
    let (url, sha256) = LIMA;
    fs_err::tokio::create_dir_all(folder.join("lima")).await?;
    installed(url, sha256, folder, "bin/limactl", Packed::Whole("./bin/limactl")).await?;
    installed(SCRIPT, SCRIPT_SHA256, folder, SCRIPT_AT, Packed::Bare).await?;
    Ok(fs_err::tokio::read_to_string(folder.join(SCRIPT_AT)).await?)
}

pub async fn carried(guest: &Guest, file: &str, folder: &Path, path: &OsStr) -> Result<(), Unmet> {
    let file = match guest {
        Guest::Make => Some(file),
        Guest::Made { running: _, edits: _ } => None,
    };
    for step in steps(guest) {
        let mut command = limactl(folder, path)?;
        let mut child = command.args(&step).stdin(if file.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(io::stderr()).spawn()?;
        if let (Some(file), Some(mut input)) = (file, child.stdin.take()) {
            input.write_all(file.as_bytes()).await?;
        }
        let status = child.wait().await?;
        status.success().ok_or_else(|| Unmet::Ended { command: step.join(" "), status })?;
    }
    Ok(())
}

fn limactl(folder: &Path, path: &OsStr) -> Result<Command, JoinPathsError> {
    let bin = folder.join("bin");
    let mut command = Command::new(bin.join("limactl"));
    command.env("LIMA_HOME", folder.join("lima")).env("PATH", env::join_paths(iter::once(bin).chain(env::split_paths(path)))?).stdin(Stdio::null());
    Ok(command)
}
