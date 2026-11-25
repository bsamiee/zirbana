//! The guest a Mac runs Docker in, row 02 of `docs/ARCHITECTURE.md` section 03.
//!
//! `limactl` alone, fetched into the engine's folder on first need at its pin and driven by arguments and exit codes under Lima's home of that
//! folder.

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

/// Lima's archive for this computer's architecture and its SHA-256 (decision 413).
///
/// Each is Lima's release v2.3.0 as its `SHA256SUMS` states it, read on 2026-11-24, and each architecture the engine is built for names one.
pub const LIMA: (&str, &str) = cfg_select! {
    target_arch = "aarch64" => ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-arm64.tar.gz", "b7af444bd8f91d3c307477e562f2cf3bd7595d62b9429185e4fa841563578cfc"),
    target_arch = "x86_64" => ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-x86_64.tar.gz", "d58bc7d6b8158d638720d8c8fdb17eb58527dfead6a29a5b60f48a35ee4a65a6"),
};

/// What keeps the engine's guest from its stated state.
#[derive(Debug, thiserror::Error)]
pub enum Unmet {
    #[error("could not fetch a program the guest needs")]
    Fetch(#[from] Unfetched),
    /// A command of `limactl` that ended otherwise than 0, whose own error it printed, Apple's refusal of a size among them (decision 427).
    #[error("`limactl {command}` ended with {status}")]
    Ended { command: String, status: ExitStatus },
    #[error("the engine's folder holds `:`, which `PATH` cannot")]
    Path(#[from] JoinPathsError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The exclusive lock of `lima/start.lock` of the engine's folder, held while the returned file is open (decision 415).
///
/// A command that starts the guest takes it first, and a second command waits on a blocking task until the first closes its file.
pub async fn locked(folder: &Path) -> io::Result<fs_err::File> {
    let lima = folder.join("lima");
    fs_err::tokio::create_dir_all(&lima).await?;
    let file = fs_err::tokio::OpenOptions::new().write(true).create(true).truncate(false).open(lima.join("start.lock")).await?.into_std().await;
    task::spawn_blocking(move || file.lock().map(|()| file)).await?
}

/// What `limactl list --json zirbana` prints of the engine's guest, under the engine's folder `folder` and the caller's `PATH`.
///
/// Nothing is made or fetched, since `plan` changes nothing (`docs/SHAPE.md` section 04), and where the engine's `limactl` or the guest's folder
/// under Lima's home is absent no guest was made, and no `limactl` runs.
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

/// The names of the containers that run on the guest's Docker, which a planned restart of the guest stops (decision 515).
pub async fn running(docker: &Docker) -> Result<Vec<String>, DriverError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    Ok(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect())
}

/// Makes Lima's home of the engine's folder and puts `limactl` and Docker's install script at their pins there, and returns the script's text.
///
/// It runs before a first call of `limactl` (decisions 203, 206, and 413), and the guest's file holds the script's text. Each fetches where what is
/// present is not at its pin: Lima's archive unpacked whole beside `bin` (decision 414), and the script.
pub async fn prepared(folder: &Path) -> Result<String, Unmet> {
    /// Where Docker's install script sits in the engine's folder once fetched at its pin.
    const SCRIPT_AT: &str = "lib/install.sh";
    let (url, sha256) = LIMA;
    fs_err::tokio::create_dir_all(folder.join("lima")).await?;
    installed(url, sha256, folder, "bin/limactl", Packed::Whole("./bin/limactl")).await?;
    installed(SCRIPT, SCRIPT_SHA256, folder, SCRIPT_AT, Packed::Bare).await?;
    Ok(fs_err::tokio::read_to_string(folder.join(SCRIPT_AT)).await?)
}

/// Carries out what the guest needs, each command of `limactl` in turn once the folder is `prepared`.
///
/// A planned restart is among them (decision 440), and a guest made afresh reads `file`, the guest's file, on its standard input.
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

/// A command of the engine's `limactl` under Lima's home of the engine's folder, with the engine's `bin/` first on `PATH` (decision 206).
fn limactl(folder: &Path, path: &OsStr) -> Result<Command, JoinPathsError> {
    let bin = folder.join("bin");
    let mut command = Command::new(bin.join("limactl"));
    command.env("LIMA_HOME", folder.join("lima")).env("PATH", env::join_paths(iter::once(bin).chain(env::split_paths(path)))?).stdin(Stdio::null());
    Ok(command)
}
