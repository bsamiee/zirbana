use core::time::Duration;
use std::io;
use std::path::Path;

use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use tempfile::TempDir;
use zirbana_docker::{Docker, Host};
use zirbana_docker_tests::Object;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod checkout;
mod commands;
pub(crate) mod containers;
#[cfg(target_os = "linux")]
pub(crate) mod deployment;
pub(crate) mod endpoint;
pub(crate) mod examples;
pub(crate) mod fixtures;
#[cfg(target_os = "linux")]
pub(crate) mod machines;
#[cfg(target_os = "linux")]
pub(crate) mod names;
pub(crate) mod programs;
pub(crate) mod services;
pub(crate) mod stores;
#[cfg(target_os = "linux")]
pub(crate) mod suppliers;
mod workers;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ENGINE: &str = env!("CARGO_BIN_EXE_zirbana");

pub(crate) const WITHIN: Duration = Duration::from_mins(2);

// --- [FIXTURES] ------------------------------------------------------------------------

pub(crate) fn home() -> io::Result<TempDir> { TempDir::new_in("/tmp") }

pub(crate) fn link_sdk(parent: &Path) -> io::Result<()> {
    let packages = parent.join("node_modules");
    fs_err::create_dir(&packages)?;
    fs_err::os::unix::fs::symlink(concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana"), packages.join("zirbana"))
}

pub(crate) fn unique(purpose: &str) -> String {
    let suffix = UnwrapErr(SysRng).random::<[u8; 6]>();
    format!("{purpose}-{}", hex::encode(suffix))
}

// --- [OWNERSHIP]

pub(crate) fn own(docker: &Docker, objects: &[Object<'_>]) -> io::Result<()> {
    let Host { machine, socket, .. } = docker.host();
    let engine = machine.client().map_or_else(|| format!("unix://{}", socket.display()), |client| format!("ssh://{}@{}:{}", client.config().user, client.config().host, client.config().port));
    zirbana_docker_tests::own(Some(&engine), objects)
}

// --- [EXPORTS] -------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub(crate) use commands::Variant;
pub(crate) use commands::{Invocation, Report, Running, signal_client, succeeded};
pub(crate) use workers::{interrupt_worker, variant};
pub(crate) use zirbana_docker_tests::BUSYBOX;
