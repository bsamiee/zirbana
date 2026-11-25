//! The guest a Mac runs Docker in, row 02 of `docs/ARCHITECTURE.md` section 03.
//!
//! `limactl` alone, fetched into the engine's folder on first need and driven by arguments and exit codes under Lima's home of that folder.
//! `lima.pin` beside this file names Lima's archive for each Mac architecture with the SHA-256 `SHA256SUMS` of Lima's release v2.3.0 states, read
//! on 2026-11-24 (decision 413).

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
use zirbana_planner::guest::{Guest, LISTED, NAME, Observed, pinned, steps};

use super::{Docker, DriverError};
use crate::fetch::{Packed, Unfetched, installed};

/// Where Docker's install script sits in the engine's folder once fetched at its pin.
const SCRIPT_AT: &str = "lib/install.sh";

/// What keeps the engine's guest from its stated state.
#[derive(Debug, thiserror::Error)]
pub enum Unmet {
    /// The engine was built for an architecture no pin names, which no Mac runs.
    #[error("no pin of `limactl` names this computer's architecture")]
    Unpinned,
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

/// What the engine's guest is, under the engine's folder `folder` and the caller's `PATH`, with nothing made or fetched, since `plan` changes
/// nothing (`docs/SHAPE.md` section 04).
///
/// Where the engine's `limactl` or the guest's folder under Lima's home is absent no guest was made, and no `limactl` runs.
pub async fn observed(folder: &Path, path: &OsStr) -> Result<Observed, Unmet> {
    for place in [folder.join("bin/limactl"), folder.join("lima").join(NAME)] {
        if !fs_err::tokio::try_exists(place).await? {
            return Ok(Observed::Absent);
        }
    }
    let output = limactl(folder, path)?.args(LISTED).output().await?;
    output.status.success().ok_or_else(|| Unmet::Ended { command: LISTED.join(" "), status: output.status })?;
    Ok(Observed::Listed(output.stdout))
}

/// The names of the containers that run on the guest's Docker, which a planned restart of the guest stops (decision 515).
pub async fn running(docker: &Docker) -> Result<Vec<String>, DriverError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    Ok(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect())
}

/// Makes Lima's home of the engine's folder and puts `limactl` and Docker's install script at their pins there, before a first call of
/// `limactl` (decisions 203, 206, and 413).
///
/// Each fetches where what is present is not at its pin: Lima's archive unpacked whole beside `bin` (decision 414), and the script whose bytes
/// the guest's file holds.
pub async fn prepared(folder: &Path) -> Result<(), Unmet> {
    let (url, sha256) = pinned(include_str!("lima.pin"), env::consts::ARCH).ok_or(Unmet::Unpinned)?;
    fs_err::tokio::create_dir_all(folder.join("lima")).await?;
    installed(url, sha256, folder, "bin/limactl", Packed::Whole("./bin/limactl")).await?;
    Ok(installed(SCRIPT, SCRIPT_SHA256, folder, SCRIPT_AT, Packed::Bare).await?)
}

/// Carries out what the guest needs, each command of `limactl` in turn once the folder is `prepared`, a planned restart among them (decision
/// 440).
///
/// A guest made afresh reads the file `written` gives of the script's text on its standard input.
pub async fn carried(guest: &Guest, written: impl FnOnce(&str) -> String, folder: &Path, path: &OsStr) -> Result<(), Unmet> {
    let file = match guest {
        Guest::Make => Some(written(&fs_err::tokio::read_to_string(folder.join(SCRIPT_AT)).await?)),
        Guest::Start | Guest::Unchanged | Guest::Restart { running: _, edits: _ } => None,
    };
    for step in steps(guest) {
        let mut command = limactl(folder, path)?;
        let mut child = command.args(&step).stdin(if file.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(io::stderr()).spawn()?;
        if let (Some(file), Some(mut input)) = (&file, child.stdin.take()) {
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
