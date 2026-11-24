//! Colima's guest on a Mac, the engine's Docker there.
//!
//! The `colima start` that runs the guest at the size `docker` of `local` states, what a guest needs from what the driver saw of it, the commands
//! of `colima` that carry that out, and the file a program's pin names for an architecture.

use core::marker::PhantomData;
use core::num::NonZero;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::DeserializeSeed as _;
use serde_path_to_error::Track;
use zirbana_document::{Docker, Scope};
use zirbana_types::{Object, Size};

use crate::supervisor::{Own, kept};

/// The engine's profile of Colima (decision 206).
const PROFILE: &str = "zirbana";

/// The arguments of `colima` that print the status of the engine's guest as one JSON object.
pub const STATUS: [&str; 4] = ["status", "--json", "--profile", PROFILE];

/// A command of `colima`: the arguments after the program, and the variables it runs with.
#[derive(Debug)]
pub struct Invocation {
    pub arguments: Vec<String>,
    pub environment: [(&'static str, PathBuf); 2],
}

/// What the driver saw of the guest.
#[derive(Debug, PartialEq, Eq)]
pub enum Observed {
    /// No guest runs: the engine's folder holds no home or no `colima` for one, or Colima's status exits 1 as it does for a stopped profile.
    Stopped,
    /// A guest runs, and its status printed these bytes.
    Running(Vec<u8>),
    /// A guest runs whose Docker refuses the engine's API version as too new.
    Outdated,
}

/// What a guest needs to run at its stated size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guest {
    Start,
    Unchanged,
    Restart,
    /// Its system made again from Colima's pinned image, its Docker data kept (decision 429).
    Replace,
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
    let gibibytes = gibibytes.trim_end_matches('0').trim_end_matches('.');
    let arguments = ["start", "--profile", PROFILE, "--activate=false", "--cpus", &cpus, "--memory", gibibytes, "--disk", "100", "--vm-type", "vz", "--runtime", "docker", "--mount", "none"];
    let folder = kept(Scope::User, home, Own::Folder);
    let environment = [("COLIMA_HOME", folder.join("colima")), ("DOCKER_CONFIG", folder.join("docker"))];
    Invocation { arguments: arguments.map(str::to_owned).into(), environment }
}

/// What the guest needs, from what the driver saw of it: a start where none runs (decision 208), and a replacement where its Docker refuses the
/// engine's API version (decision 429).
///
/// A running guest restarts where a stated `cpus` or `memory` differs from what its status reports, memory compared as the bytes `start` gives it
/// (decisions 210 and 426). The status is the one object Colima prints, so text after it and a list in its place fail at the root.
pub fn guest(docker: &Docker, observed: &Observed) -> Result<Guest, serde_path_to_error::Error<serde_json::Error>> {
    /// The fields of Colima's status a guest's size is read from.
    #[derive(Deserialize)]
    struct Reported {
        cpu: u16,
        memory: u64,
    }
    match observed {
        Observed::Stopped => Ok(Guest::Start),
        Observed::Outdated => Ok(Guest::Replace),
        Observed::Running(status) => {
            let Docker { cpus, memory, start: _ } = docker;
            let (mut json, mut track) = (serde_json::Deserializer::from_slice(status), Track::new());
            let Reported { cpu, memory: reported } = Object::<Reported>(PhantomData)
                .deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track))
                .and_then(|decoded| json.end().map(|()| decoded))
                .map_err(|source| serde_path_to_error::Error::new(track.path(), source))?;
            let differs = cpus.is_some_and(|cpus| cpus.get() != cpu) || memory.is_some_and(|Size(bytes)| mebibytes(bytes.get()) << 20 != reported);
            Ok(if differs { Guest::Restart } else { Guest::Unchanged })
        }
    }
}

/// The commands of `colima` that carry out what the guest needs, in order, each the arguments after the program, `start` being the arguments of
/// [`start`].
///
/// A restart stops the guest first, since Colima ignores a size given to a running guest (decision 440), and a replacement deletes it first with
/// its Docker data kept, which `--data` alone deletes, and with no prompt (decision 429).
#[must_use]
pub fn steps(guest: Guest, start: Vec<String>) -> Vec<Vec<String>> {
    match guest {
        Guest::Start => vec![start],
        Guest::Unchanged => Vec::new(),
        Guest::Restart => vec![["stop", "--profile", PROFILE].map(str::to_owned).into(), start],
        Guest::Replace => vec![["delete", "--profile", PROFILE, "--force"].map(str::to_owned).into(), start],
    }
}

/// The URL and the SHA-256 of the file `pin` names for `arch`, as Rust names an architecture, a pin holding one row of the three per
/// architecture (decision 413).
#[must_use]
pub fn pinned<'pin>(pin: &'pin str, arch: &str) -> Option<(&'pin str, &'pin str)> {
    pin.lines().map(str::split_ascii_whitespace).find_map(|mut words| match (words.next_chunk().ok()?, words.next()) {
        ([named, url, sha256], None) if named == arch => Some((url, sha256)),
        ([_, _, _], _) => None,
    })
}

/// Whole MiB of a count of bytes, rounded down and never below one, since Colima runs a 0 as no memory at all (decision 426).
fn mebibytes(bytes: u64) -> u64 { (bytes >> 20).max(1) }
