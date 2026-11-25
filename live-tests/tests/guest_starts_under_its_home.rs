//! The guest a Mac runs Docker in, under Lima alone (decisions 205 to 210, 413 to 416, 426, 429, and 440): the engine fetches `limactl` and
//! Docker's install script at their pins with each SHA-256 checked into its own folder, and again once a pin changes or the program is removed, a
//! second command waits on the first one's lock of `lima/start.lock`, a guest is seen as never made or as Lima lists it with nothing made or
//! fetched, and the engine makes its guest from its own file at the size the planner states, restarts it at another, and starts it once stopped.
//! What `file`, `guest`, and `steps` give is tested with no program in `tests/src/guest.rs`.
//!
//! The observation and step cases run a stand-in `limactl`, a shell script that records what it was run with. The guest case runs the real
//! `limactl` under a home of its own, a temporary folder under `/tmp`, since Lima refuses a socket path past 104 bytes, so the guest `zirbana`
//! sits under `<home>/.zirbana/lima` and nowhere else, and it runs at 2 processors and 2 GiB, then 1 processor and 1.5 GiB. Lima keeps the image
//! it fetches in the Mac's own `~/Library/Caches/lima`, as the engine's guest does. The case deletes that guest on every path out, and it leaves
//! the Mac's own Colima, Lima, and Docker settings as it found them, since every command it runs names that home.

#![feature(exit_status_error)]

use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatusError, Output, Stdio};
use std::{env, thread};

use bollard::models::VolumeCreateRequest;
use nonempty_collections::nev;
use rstest::rstest;
use tempfile::TempDir;
use tokio::time::{self, Instant};
use zirbana_document::Docker;
use zirbana_drivers::docker::guest::{Unmet, carried, locked, observed, prepared};
use zirbana_drivers::docker::reached;
use zirbana_drivers::fetch::{Packed, Unfetched, installed};
use zirbana_planner::access::{RELEASE, endpoint};
use zirbana_planner::guest::{Guest, LISTED, Unplanned, file, guest, pinned, steps};
use zirbana_types::{Os, Size};

/// The `PATH` a caller passes, holding no Lima, so the engine's `bin/` alone gives `limactl`.
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unseen {
    #[error(transparent)]
    Guest(#[from] Unmet),
    #[error(transparent)]
    Fetch(#[from] Unfetched),
    #[error(transparent)]
    Planned(#[from] Unplanned),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Exited(#[from] ExitStatusError),
    #[error(transparent)]
    Elapsed(#[from] time::error::Elapsed),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// `docker` of `local` stating these processors and bytes.
fn sized(cpus: u16, memory: u64) -> Docker { Docker { cpus: NonZero::new(cpus), memory: NonZero::new(memory).map(Size), start: None } }

/// The engine's folder under `home`, Lima's home and the guest's folder made in it, and a stand-in `limactl` that runs `script`.
fn stood_in(home: &Path, script: &str) -> io::Result<PathBuf> {
    let folder = home.join(".zirbana");
    fs_err::create_dir_all(folder.join("lima/zirbana"))?;
    fs_err::create_dir_all(folder.join("bin"))?;
    fs_err::write(folder.join("bin/limactl"), format!("#!/bin/sh\n{script}\n"))?;
    fs_err::set_permissions(folder.join("bin/limactl"), Permissions::from_mode(0o755))?;
    Ok(folder)
}

#[tokio::test]
async fn a_second_command_waits_on_the_first_ones_lock() -> Result<(), Unseen> {
    let folder = TempDir::new_in("/tmp")?;
    let first = locked(folder.path()).await?;
    let second = tokio::select! {
        biased;
        held = locked(folder.path()) => Some(held?),
        () = time::sleep(Duration::from_secs(3)) => None,
    };
    assert_matches!(second, None, "decision 415: a second command waits while the first holds `lima/start.lock`");
    let waiting = tokio::spawn({
        let folder = folder.path().to_owned();
        async move { locked(&folder).await }
    });
    time::sleep(Duration::from_millis(200)).await;
    drop(first);
    // Decision 415: the waiting command wakes at the release, where one that tried again each second would wake up to a second later.
    time::timeout(Duration::from_millis(300), waiting).await?.map_err(io::Error::from)??;
    Ok(())
}

#[rstest]
#[case::nothing(&[], &[])]
#[case::lima_s_home_alone(&["lima"], &["lima"])]
#[case::a_guest_s_folder_with_no_limactl(&["lima/zirbana"], &["lima"])]
#[tokio::test]
async fn a_folder_with_no_guest_is_seen_as_never_made_and_left_as_it_was(#[case] made: &[&str], #[case] top: &[&str]) -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let folder = home.path().join(".zirbana");
    fs_err::tokio::create_dir_all(&folder).await?;
    for name in made {
        fs_err::tokio::create_dir_all(folder.join(name)).await?;
    }
    let observation = observed(&folder, OsStr::new(PATH)).await?;
    let (mut entries, mut left) = (fs_err::tokio::read_dir(&folder).await?, Vec::new());
    while let Some(entry) = entries.next_entry().await? {
        left.push(entry.file_name());
    }
    let guest_s = fs_err::tokio::read_dir(folder.join("lima/zirbana")).await.ok();
    assert_eq!(observation, None, "no guest was made without the engine's `limactl` and the guest's folder");
    assert_eq!(
        (left, guest_s.is_some()),
        (top.iter().map(Into::into).collect::<Vec<_>>(), made.contains(&"lima/zirbana")),
        "`docs/SHAPE.md` section 04: `plan` changes nothing, so an observation makes no folder and fetches no program"
    );
    Ok(())
}

#[tokio::test]
async fn a_guest_is_seen_from_its_listing_under_lima_s_home_of_the_engine_s_folder() -> Result<(), Unseen> {
    /// Lima's listing of a running guest of 2 processors and 2 GiB at the release the engine pins, as `limactl list --json` prints one.
    const PRINTED: &str = r#"{"name":"zirbana","status":"Running","cpus":2,"memory":2147483648,"disk":107374182400,"param":{"release":"29.10.1"}}"#;
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    // `limactl` records its arguments, `LIMA_HOME`, and `PATH`, and prints a listing.
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" \"${{LIMA_HOME-none}}\" \"$PATH\" > '{}'\nprintf '%s\\n' '{PRINTED}'", seen.display()))?;
    let observation = observed(&folder, OsStr::new(PATH)).await?;
    let ran = fs_err::tokio::read_to_string(&seen).await?;
    assert_eq!(
        ran.lines().collect::<Vec<_>>(),
        [LISTED.join(" "), folder.join("lima").display().to_string(), format!("{}:{PATH}", folder.join("bin").display())],
        "decision 206: the listing under `LIMA_HOME` of the engine's folder, with the engine's `bin/` first on `PATH`"
    );
    assert_eq!(observation, Some(format!("{PRINTED}\n").into_bytes()), "the bytes Lima printed, for the planner to read");
    Ok(())
}

#[tokio::test]
async fn a_listing_that_ends_other_than_0_is_refused() -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let folder = stood_in(home.path(), "exit 1")?;
    let observation = observed(&folder, OsStr::new(PATH)).await;
    assert_matches!(
        observation,
        Err(Unmet::Ended { command, status }) if command == LISTED.join(" ") && status.code() == Some(1),
        "Lima lists a made guest running or stopped, so another exit is Lima's own failure"
    );
    Ok(())
}

#[rstest]
#[case::made(Guest::Make)]
#[case::started(Guest::Made { running: false, edits: None })]
#[case::restarted(Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned()]) })]
#[tokio::test]
async fn each_step_runs_in_turn_and_a_guest_made_reads_the_engine_s_file(#[case] needed: Guest) -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let (seen, read) = (home.path().join("seen"), home.path().join("read"));
    // `limactl` records each command and what it read on its standard input.
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\ncat >> '{}'", seen.display(), read.display()))?;
    let written = file(&sized(2, 2 << 30), NonZero::<usize>::MIN, NonZero::<u64>::MIN, "#!/bin/sh\n");
    let planned = steps(&needed).into_iter().map(|step| step.join(" ")).collect::<Vec<_>>();
    carried(&needed, &written, &folder, OsStr::new(PATH)).await?;
    let read = fs_err::tokio::read_to_string(&read).await?;
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?.lines().collect::<Vec<_>>(), planned, "{needed:?}: each step of `steps` in its order");
    let want = match needed {
        Guest::Make => written,
        Guest::Made { running: _, edits: _ } => String::new(),
    };
    assert_eq!(read, want, "{needed:?}: the engine's file on the made guest's standard input alone");
    Ok(())
}

#[tokio::test]
async fn a_refused_step_ends_the_rest() -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\nexit 3", seen.display()))?;
    let outcome = carried(&Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned()]) }, "", &folder, OsStr::new(PATH)).await;
    // Decision 427: Lima's refusal, Apple's among them, fails the command with Lima's exit; decision 440: a restart stops the guest first.
    assert_matches!(outcome, Err(Unmet::Ended { command, status }) if command == "stop zirbana" && status.code() == Some(3), "the stop's own exit");
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?, "stop zirbana\n", "no step after the refused one");
    Ok(())
}

#[tokio::test]
async fn an_archive_of_another_hash_leaves_nothing_in_the_folder() -> Result<(), Unseen> {
    const PINNED: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    let (url, sha256) = pinned(include_str!("../../crates/drivers/src/docker/lima.pin"), env::consts::ARCH).ok_or(Unmet::Unpinned)?;
    let folder = TempDir::new_in("/tmp")?;
    let fetch = installed(url, PINNED, folder.path(), "bin/limactl", Packed::Whole("./bin/limactl")).await;
    assert_matches!(fetch, Err(Unfetched::Mismatch { url: _, pinned: PINNED, found }) if found == sha256, "the SHA-256 of Lima's `SHA256SUMS`, against a pin it differs from");
    let mut left = fs_err::tokio::read_dir(folder.path().join("bin")).await?;
    assert_matches!(left.next_entry().await?.map(|entry| entry.file_name()), None, "nothing unpacked, and no partial file or receipt kept");
    Ok(())
}

#[tokio::test]
async fn a_program_at_its_pin_is_fetched_again_once_its_pin_changes() -> Result<(), Unseen> {
    /// A URL no fetch reaches, since `.invalid` names no host (RFC 6761).
    const NOWHERE: &str = "https://zirbana.invalid/lima.tar.gz";
    const CHANGED: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    let (url, pin) = pinned(include_str!("../../crates/drivers/src/docker/lima.pin"), env::consts::ARCH).ok_or(Unmet::Unpinned)?;
    let folder = TempDir::new_in("/tmp")?;
    let install = async |from, sha256| installed(from, sha256, folder.path(), "bin/limactl", Packed::Whole("./bin/limactl")).await;
    install(url, pin).await?;
    let (unchanged, changed) = (install(NOWHERE, pin).await, install(NOWHERE, CHANGED).await);
    let program = tokio::process::Command::new(folder.path().join("bin/limactl")).arg("--version").stdin(Stdio::null()).output().await?;
    fs_err::tokio::remove_file(folder.path().join("bin/limactl")).await?;
    let removed = install(NOWHERE, pin).await;
    assert_matches!(unchanged, Ok(()), "decision 413: the program present is at its pin, so nothing is asked of {NOWHERE}");
    assert_matches!(changed, Err(Unfetched::Request(_)), "decision 413: a program of another pin is fetched again, here from {NOWHERE}");
    assert_eq!(program.stdout, b"limactl version 2.3.0\n", "the program fetched first stays where a fetch fails");
    assert_matches!(removed, Err(Unfetched::Request(_)), "a program removed beside its receipt is fetched again, here from {NOWHERE}");
    Ok(())
}

/// A home whose guest is deleted when dropped.
struct Home(TempDir);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }

    /// Runs the engine's `limactl` under Lima's home of the engine's folder, its errors written where the case's are, and fails where it exits
    /// other than 0.
    fn ran<I>(&self, arguments: I) -> Result<Output, Unseen>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let folder = self.folder();
        let output = Command::new(folder.join("bin/limactl")).args(arguments).env("LIMA_HOME", folder.join("lima")).env("PATH", PATH).stdin(Stdio::null()).stderr(Stdio::inherit()).output()?;
        output.status.exit_ok()?;
        Ok(output)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let made = fs_err::exists(self.folder().join("bin/limactl")).and_then(|fetched| Ok(fetched && fs_err::exists(self.folder().join("lima/zirbana"))?)).map_err(Unseen::from);
        let deleted = made.and_then(|made| if made { self.ran(["delete", "--force", "zirbana"]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes its guest: {deleted:?}");
    }
}

#[test]
fn the_guest_is_made_restarted_and_started_under_its_home() -> Result<(), Unseen> {
    let home = Home(TempDir::new_in("/tmp")?);
    let (folder, path, began, mut log) = (home.folder(), OsStr::new(PATH), Instant::now(), io::stdout());
    // Decision 205: the home read through its links, `/private/tmp` for `/tmp`, as Lima reads it.
    let resolved = fs_err::canonicalize(home.0.path())?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (small, smaller) = (sized(2, 2 << 30), sized(1, 3 << 29));
    // What the planner makes of what the driver sees of the guest for `docker`, and that carried out with the engine's file of `docker`.
    let planned = |docker: &Docker| Ok::<_, Unseen>(guest(docker, &resolved, runtime.block_on(observed(&folder, path))?.as_deref(), true)?);
    let carry = |needed: &Guest, docker: &Docker, script: &str| runtime.block_on(carried(needed, &file(docker, NonZero::<usize>::MIN, NonZero::<u64>::MIN, script), &folder, path));
    let listed = || home.ran(["list", "--format", "{{.Status}} {{.CPUs}} {{.Memory}}", "zirbana"]).map(|output| String::from_utf8_lossy(&output.stdout).trim_end().to_owned());
    let _lock = runtime.block_on(locked(&folder))?;

    assert_eq!(planned(&small)?, Some(Guest::Make), "decision 208: no guest was made under a new home");
    // Decisions 206, 413, and 414: `limactl` arrives in `bin/` at its release with Lima's sibling folders beside it, and the script at its pin.
    let script = runtime.block_on(prepared(&folder))?;
    writeln!(log, "fetched in {:.1} s", began.elapsed().as_secs_f64())?;
    let version = String::from_utf8(home.ran(["--version"])?.stdout).map_err(io::Error::other)?;
    assert_eq!(
        (version.as_str(), fs_err::exists(folder.join("libexec/lima/lima-driver-krunkit"))?, script.len()),
        ("limactl version 2.3.0\n", true, 23_957),
        "Lima's pinned release runs from the engine's folder, and the script at its pinned commit sits beside it"
    );

    // Decision 207: the guest is made at the size stated, and Docker answers at the engine's socket at the release the engine pins (decision 416).
    carry(&Guest::Make, &small, &script)?;
    writeln!(log, "made at 2 processors and 2 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    let docker = reached(&endpoint(Os::Macos, &folder))?;
    assert_eq!(
        (planned(&small)?, listed()?, runtime.block_on(docker.version())?.version),
        (Some(Guest::Made { running: true, edits: None }), "Running 2 2147483648".to_owned(), Some(RELEASE.to_owned())),
        "decision 210: a guest at its stated size runs on, and decision 416: its Docker at the pinned release"
    );
    runtime.block_on(docker.create_volume(VolumeCreateRequest { name: Some("zirbana-trial-guest-kept".to_owned()), ..VolumeCreateRequest::default() }))?;

    // Decision 440: another stated size is a planned restart, a stop, an edit of the guest's file, and a start, after which Lima lists that size.
    let restart = planned(&smaller)?.ok_or_else(|| io::Error::other("no guest planned"))?;
    assert_eq!(restart, Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned()]) }, "decision 210");
    carry(&restart, &smaller, &script)?;
    writeln!(log, "restarted at 1 processor and 1.5 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    let kept = runtime.block_on(reached(&endpoint(Os::Macos, &folder))?.inspect_volume("zirbana-trial-guest-kept"))?;
    assert_eq!(
        (planned(&smaller)?, listed()?, kept.name),
        (Some(Guest::Made { running: true, edits: None }), "Running 1 1610612736".to_owned(), "zirbana-trial-guest-kept".to_owned()),
        "decision 210: the restarted guest at its stated size, and its volume kept"
    );

    // Decision 208: a guest stopped at its file is started by its name.
    home.ran(["stop", "zirbana"])?;
    let start = planned(&smaller)?.ok_or_else(|| io::Error::other("no guest planned"))?;
    assert_eq!(start, Guest::Made { running: false, edits: None }, "Lima lists a stopped guest at the size its file states");
    carry(&start, &smaller, &script)?;
    writeln!(log, "started again by {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!((planned(&smaller)?, listed()?), (Some(Guest::Made { running: true, edits: None }), "Running 1 1610612736".to_owned()), "the started guest runs on");
    Ok(())
}
