//! Colima's guest on a Mac, row 02 of `docs/ARCHITECTURE.md` section 03: `colima` with `lima` and the `docker` client, fetched into the engine's
//! folder and driven by arguments and exit codes.
//!
//! Each program's pin beside this file names its file for each Mac architecture with the SHA-256 its publisher states, read on 2026-11-24 from
//! `colima-Darwin-<arch>.sha256sum` of Colima's release v0.10.3, `SHA256SUMS` of Lima's release v2.3.0, and `docker-29.10.0.tgz.sha256` beside
//! each archive of `download.docker.com/mac/static/stable/<arch>/` (decision 413).

use core::iter;
use core::time::Duration;
use std::env::{self, JoinPathsError};
use std::ffi::OsStr;
use std::fs::TryLockError;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use tokio::process::Command;
use tokio::time;
use zirbana_planner::access::endpoint;
use zirbana_planner::colima::{Guest, Invocation, Observed, STATUS, pinned, steps};
use zirbana_resolver::Os;

use super::{DriverError, reached};
use crate::fetch::{Packed, Unfetched, installed};

/// What keeps the engine's guest from its stated state.
#[derive(Debug, thiserror::Error)]
pub enum GuestError {
    /// The engine was built for an architecture no pin names, which no Mac runs.
    #[error("no pin of `{program}` names this computer's architecture")]
    Unpinned { program: &'static str },
    #[error("could not fetch a program Colima needs")]
    Fetch(#[from] Unfetched),
    /// A command of `colima`, whose own error it printed, Apple's refusal of a size among them (decision 427).
    #[error("`colima {command}` ended with {status}")]
    Ended { command: String, status: ExitStatus },
    #[error("the engine's folder holds `:`, which `PATH` cannot")]
    Path(#[from] JoinPathsError),
    #[error(transparent)]
    Docker(#[from] DriverError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The exclusive lock of `colima/start.lock` of the engine's folder, held while the returned file is open, which a command that starts Colima
/// takes first (decision 415).
///
/// A second command tries again each second until the first closes its file.
pub async fn locked(folder: &Path) -> io::Result<fs_err::File> {
    fs_err::tokio::create_dir_all(folder.join("colima")).await?;
    let file = fs_err::tokio::OpenOptions::new().write(true).create(true).truncate(false).open(folder.join("colima/start.lock")).await?.into_std().await;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => time::sleep(Duration::from_secs(1)).await,
            Err(TryLockError::Error(source)) => return Err(source),
        }
    }
}

/// What the engine's guest is, under the engine's folder `folder` and the caller's `PATH`.
///
/// Its folders are made and its programs fetched where absent first (decision 206), so no call of `colima` reads a home other than the engine's.
/// A guest runs where its status prints, and its Docker then answers a ping at the engine's API version or refuses it as too new (decision 429).
pub async fn observed(invocation: &Invocation, folder: &Path, path: &OsStr) -> Result<Observed, GuestError> {
    /// Each program Colima needs, by its pin, the place of its program under the engine's folder, and how its file holds it: `colima` itself, Lima's
    /// archive unpacked whole beside `bin` (decision 414), and the client alone of Docker's archive (decisions 206 and 413).
    const PROGRAMS: [(&str, &str, Packed); 3] = [
        (include_str!("colima.pin"), "bin/colima", Packed::Bare),
        (include_str!("lima.pin"), "bin/limactl", Packed::Whole("./bin/limactl")),
        (include_str!("docker.pin"), "bin/docker", Packed::Member("docker/docker")),
    ];
    for (_, home) in &invocation.environment {
        fs_err::tokio::create_dir_all(home).await?;
    }
    for (pin, into, packed) in PROGRAMS {
        if !fs_err::tokio::try_exists(folder.join(into)).await? {
            let (url, sha256) = pinned(pin, env::consts::ARCH).ok_or(GuestError::Unpinned { program: into })?;
            installed(url, sha256, folder, into, packed).await?;
        }
    }
    let status = colima(&invocation.environment, folder, path)?.args(STATUS).stderr(Stdio::null()).output().await?;
    if !status.status.success() {
        return Ok(Observed::Stopped);
    }
    match reached(&endpoint(Os::Macos, folder)).map_err(DriverError::from)?.ping().await.map_err(DriverError::from) {
        Ok(_) => Ok(Observed::Running(status.stdout)),
        Err(DriverError::Outdated { message: _ }) => Ok(Observed::Outdated),
        Err(
            source @ (DriverError::Moved { image: _, digest: _ }
            | DriverError::Registry { image: _, source: _ }
            | DriverError::Unanswered { subject: _ }
            | DriverError::Unready { name: _, reason: _ }
            | DriverError::Record { file: _, source: _ }
            | DriverError::Renewal(_)
            | DriverError::Docker(_)),
        ) => Err(source.into()),
    }
}

/// Carries out what the guest needs, each command of `colima` in turn, a planned restart and a replacement among them (decisions 429 and 440).
pub async fn carried(guest: Guest, invocation: Invocation, folder: &Path, path: &OsStr) -> Result<(), GuestError> {
    let Invocation { arguments, environment } = invocation;
    for step in steps(guest, arguments) {
        let status = colima(&environment, folder, path)?.args(&step).status().await?;
        status.success().ok_or_else(|| GuestError::Ended { command: step.join(" "), status })?;
    }
    Ok(())
}

/// A command of the engine's `colima` under its variables, with the engine's `bin/` first on `PATH` and no `LIMA_HOME`, which Colima would obey
/// over the Lima folder of its own home (decision 206).
fn colima(environment: &[(&'static str, PathBuf); 2], folder: &Path, path: &OsStr) -> Result<Command, JoinPathsError> {
    let bin = folder.join("bin");
    let mut command = Command::new(bin.join("colima"));
    command.envs(environment.iter().map(|(name, value)| (name, value))).env("PATH", env::join_paths(iter::once(bin).chain(env::split_paths(path)))?).env_remove("LIMA_HOME").stdin(Stdio::null());
    Ok(command)
}
