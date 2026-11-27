use core::iter;
use std::ffi::OsStr;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::{env, io};

use bollard::query_parameters::ListContainersOptions;
use futures::future::{self, OptionFuture};
use nonempty_collections::NEVec;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::task;
use validated::Validated;
use zirbana_planner::docker::access::{SCRIPT, SCRIPT_SHA256};
use zirbana_planner::docker::guest::{Guest, LISTED, steps};
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_types::Scope;

use super::Docker;
use crate::fetch::{Packed, client, installed};
use crate::{DriverError, ssh};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn locked(home: &Path) -> Result<fs_err::File, DriverError> {
    let (lima, lock) = (kept(Scope::User, home, Own::In(Subfolder::Lima)), kept(Scope::User, home, Own::GuestLock));
    let held = task::spawn_blocking(move || -> io::Result<fs_err::File> {
        fs_err::create_dir_all(lima)?;
        let file = fs_err::File::create(lock)?;
        file.lock()?;
        Ok(file)
    });
    Ok(held.await.map_err(io::Error::from)??)
}

pub async fn observed(home: &Path, path: &OsStr) -> Result<Option<Vec<u8>>, DriverError> {
    for own in [Own::Limactl, Own::Guest] {
        if !fs_err::tokio::try_exists(kept(Scope::User, home, own)).await? {
            return Ok(None);
        }
    }
    let mut command = limactl(home, path)?;
    let output = command.args(LISTED).stderr(io::stderr()).output().await?;
    ended(&command, output.status)?;
    Ok(Some(output.stdout))
}

pub async fn running(docker: &Docker) -> Result<Vec<String>, DriverError> {
    let listed = docker.list_containers(None::<ListContainersOptions>).await?;
    Ok(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect())
}

pub async fn prepared(home: &Path) -> Result<String, NEVec<DriverError>> {
    const LIMA: (&str, &str) = cfg_select! {
        target_arch = "aarch64" => ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-arm64.tar.gz", "b7af444bd8f91d3c307477e562f2cf3bd7595d62b9429185e4fa841563578cfc"),
        target_arch = "x86_64" => ("https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-x86_64.tar.gz", "d58bc7d6b8158d638720d8c8fdb17eb58527dfead6a29a5b60f48a35ee4a65a6"),
    };
    let ((url, sha256), script) = (LIMA, kept(Scope::User, home, Own::Install));
    fs_err::tokio::create_dir_all(kept(Scope::User, home, Own::In(Subfolder::Lima))).await.map_err(DriverError::from)?;
    let client = client().map_err(DriverError::from)?;
    let unpacked = installed(&client, url, sha256, Packed::Tarball { root: kept(Scope::User, home, Own::Folder), member: "./bin/limactl" });
    let placed = installed(&client, SCRIPT, SCRIPT_SHA256, Packed::File { program: script.clone() });
    let (lima, install) = future::join(unpacked, placed).await;
    Validated::from(lima).map2(Validated::from(install), |(), ()| ()).ok()?;
    Ok(fs_err::tokio::read_to_string(script).await.map_err(DriverError::from)?)
}

pub async fn carried(guest: &Guest, file: &str, home: &Path, path: &OsStr) -> Result<(), DriverError> {
    let input = match guest {
        Guest::Make => Stdio::piped,
        Guest::Made { running: _, edits: _ } => Stdio::null,
    };
    for step in steps(guest) {
        let mut command = limactl(home, path)?;
        let mut child = command.args(&step).stdin(input()).stdout(io::stderr()).spawn()?;
        let fed = OptionFuture::from(child.stdin.take().map(async move |mut stdin| stdin.write_all(file.as_bytes()).await));
        let (status, written) = future::join(child.wait(), fed).await;
        ended(&command, status?)?;
        written.transpose()?;
    }
    Ok(())
}

fn limactl(home: &Path, path: &OsStr) -> Result<Command, DriverError> {
    let bin = kept(Scope::User, home, Own::In(Subfolder::Bin));
    let mut command = Command::new(kept(Scope::User, home, Own::Limactl));
    command.env("LIMA_HOME", kept(Scope::User, home, Own::In(Subfolder::Lima))).env("PATH", env::join_paths(iter::chain([bin], env::split_paths(path)))?).stdin(Stdio::null());
    Ok(command)
}

fn ended(command: &Command, status: ExitStatus) -> Result<(), DriverError> {
    let std = command.as_std();
    status.success().ok_or_else(|| DriverError::Ended { command: ssh::spoken(iter::chain([std.get_program()], std.get_args())).display().to_string(), status })
}
