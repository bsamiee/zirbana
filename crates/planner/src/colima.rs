//! Colima's guest on a Mac, the engine's Docker there.
//!
//! The `colima start` that runs the guest at the size `docker` of `local` states, and what a guest that runs or does not needs, from the status
//! Colima printed.

use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use zirbana_document::{Docker, Scope};
use zirbana_types::Size;

use crate::supervisor::{Own, kept};

/// A command of `colima`: the arguments after the program, and the variables it runs with.
#[derive(Debug)]
pub struct Invocation {
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, PathBuf>,
}

/// What a guest needs to run at its stated size.
#[derive(Debug, PartialEq, Eq)]
pub enum Guest {
    Start,
    Unchanged,
    Restart,
}

/// The `colima start` of the engine's guest on a Mac of `processors` processors and `memory` bytes whose user's home is `home` (decisions 205 to
/// 207).
///
/// Profile `zirbana`, no Docker context made current, Colima's 100 GiB disk, the `vz` type, the `docker` runtime, and no mount, with each stated
/// size as stated (decision 427), else every processor and half the memory, under `COLIMA_HOME` and `DOCKER_CONFIG` of the engine's folder.
#[must_use]
pub fn start(docker: &Docker, processors: NonZero<usize>, memory: NonZero<u64>, home: &Path) -> Invocation {
    let Docker { cpus, memory: stated, start: _ } = docker;
    let cpus = cpus.map_or_else(|| processors.to_string(), |cpus| cpus.to_string());
    // `--memory` is a float of GiB, so a count of MiB over 1024, whose decimal ends within ten digits since 10^10 / 1024 is 9765625 (decision 426).
    let mebibytes = mebibytes(stated.map_or(memory.get() / 2, |Size(bytes)| bytes.get()));
    let gibibytes = format!("{}.{:010}", mebibytes / 1024, mebibytes % 1024 * 9_765_625);
    let arguments = ["start", "--profile", "zirbana", "--activate=false", "--cpus", &cpus, "--memory", &gibibytes, "--disk", "100", "--vm-type", "vz", "--runtime", "docker", "--mount", "none"];
    let folder = kept(Scope::User, home, Own::Folder);
    Invocation { arguments: arguments.map(str::to_owned).into(), environment: BTreeMap::from([("COLIMA_HOME".to_owned(), folder.join("colima")), ("DOCKER_CONFIG".to_owned(), folder.join("docker"))]) }
}

/// What the guest needs, from the text `colima status --json` printed, or `None` where it reported no running guest (decision 208).
///
/// A running guest restarts where a stated `cpus` or `memory` differs from what it reports, memory compared as the bytes `start` gives it
/// (decisions 210 and 426).
pub fn guest(docker: &Docker, status: Option<&str>) -> Result<Guest, serde_path_to_error::Error<serde_json::Error>> {
    /// The fields of Colima's status a guest's size is read from.
    #[derive(Deserialize)]
    struct Reported {
        cpu: u16,
        memory: u64,
    }
    let Docker { cpus, memory, start: _ } = docker;
    let Some(status) = status else { return Ok(Guest::Start) };
    let Reported { cpu, memory: reported } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(status))?;
    let differs = cpus.is_some_and(|cpus| cpus.get() != cpu) || memory.is_some_and(|Size(bytes)| mebibytes(bytes.get()) << 20 != reported);
    Ok(if differs { Guest::Restart } else { Guest::Unchanged })
}

/// Whole MiB of a count of bytes, rounded down, as Colima runs a guest's memory (decision 426).
const fn mebibytes(bytes: u64) -> u64 { bytes >> 20 }
