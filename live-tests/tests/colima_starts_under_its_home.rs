//! Colima on a Mac (decisions 206 to 210, 413 to 416, 426, 429, and 440): the engine fetches `colima`, `lima`, and the `docker` client at their
//! pinned releases with each SHA-256 checked into its own folder, and again once a pin changes, a second command waits on the first one's lock of
//! `colima/start.lock`, a guest is seen as stopped, running, or running a Docker that refuses the engine's API version with nothing made or
//! fetched, and the engine starts its guest at the size the planner states, restarts it at another, and replaces its system with its Docker data
//! kept. What `start`, `guest`, and `steps` give is tested with no program in `tests/src/colima.rs`.
//!
//! The observation and step cases run a stand-in `colima`, a shell script that records what it was run with, and a stand-in Docker on the
//! engine's socket, a Unix listener that answers one request. The guest case runs the real programs under a home of its own, a temporary folder
//! under `/tmp`, since Lima refuses a socket path past 104 bytes, so profile `zirbana` sits under `<home>/.zirbana/colima` and nowhere else, and
//! it runs at 2 processors and 2 GiB, then 1 processor and 1.5 GiB. It deletes that guest and its data on every path out, and it leaves the Mac's
//! own Colima, Lima, and Docker settings as it found them, since every command it runs names that home.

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
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixListener;
use tokio::time::{self, Instant};
use zirbana_document::Docker;
use zirbana_drivers::docker::colima::{GuestError, carried, locked, observed, prepared};
use zirbana_drivers::docker::reached;
use zirbana_drivers::fetch::{Packed, Unfetched, installed};
use zirbana_planner::access::endpoint;
use zirbana_planner::colima::{Guest, Invocation, Observed, STATUS, guest, pinned, start, steps};
use zirbana_resolver::Os;
use zirbana_types::Size;

/// The `PATH` a caller passes, holding none of the three programs, so `colima` finds `limactl` and `docker` in the engine's `bin/` alone.
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Colima's status of a running guest of 2 processors and 2 GiB, as `colima status --json` prints it.
const PRINTED: &str = r#"{"display_name":"colima [profile=zirbana]","runtime":"docker","cpu":2,"memory":2147483648,"disk":107374182400}"#;

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unseen {
    #[error(transparent)]
    Guest(#[from] GuestError),
    #[error(transparent)]
    Fetch(#[from] Unfetched),
    #[error(transparent)]
    Status(#[from] serde_path_to_error::Error<serde_json::Error>),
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

/// The engine's `colima start` of `docker` for a home, on a Mac whose own size no case reads, since each states both.
fn invocation(docker: &Docker, home: &Path) -> Invocation { start(docker, NonZero::<usize>::MIN, NonZero::<u64>::MIN, home) }

/// The engine's folder under `home` and the engine's start of 2 processors and 2 GiB there, with the start's homes made and a stand-in `colima`
/// that runs `script`.
fn stood_in(home: &Path, script: &str) -> io::Result<(PathBuf, Invocation)> {
    let (folder, invocation) = (home.join(".zirbana"), invocation(&sized(2, 2 << 30), home));
    invocation.environment.iter().try_for_each(|(_, made)| fs_err::create_dir_all(made))?;
    fs_err::create_dir_all(folder.join("bin"))?;
    fs_err::write(folder.join("bin/colima"), format!("#!/bin/sh\n{script}\n"))?;
    fs_err::set_permissions(folder.join("bin/colima"), Permissions::from_mode(0o755))?;
    Ok((folder, invocation))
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
    assert_matches!(second, None, "decision 415: a second command waits while the first holds `colima/start.lock`");
    drop(first);
    time::timeout(Duration::from_secs(3), locked(folder.path())).await??;
    Ok(())
}

#[rstest]
#[case::nothing(&[])]
#[case::homes_alone(&["colima", "docker"])]
#[tokio::test]
async fn a_folder_with_no_guest_is_seen_as_stopped_and_left_as_it_was(#[case] made: &[&str]) -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let folder = home.path().join(".zirbana");
    fs_err::tokio::create_dir_all(&folder).await?;
    for name in made {
        fs_err::tokio::create_dir_all(folder.join(name)).await?;
    }
    let observation = observed(&invocation(&sized(2, 2 << 30), home.path()), &folder, OsStr::new(PATH)).await?;
    let (mut entries, mut left) = (fs_err::tokio::read_dir(&folder).await?, Vec::new());
    while let Some(entry) = entries.next_entry().await? {
        left.push(entry.file_name());
    }
    left.sort();
    assert_eq!(observation, Observed::Stopped, "decision 206: no guest runs without the engine's homes and its `colima`");
    assert_eq!(left, made, "`docs/SHAPE.md` section 04: `plan` changes nothing, so an observation makes no folder and fetches no program");
    Ok(())
}

#[rstest]
// Colima's status exits 1 where no guest runs, and the driver asks Docker nothing.
#[case::stopped("exit 1", None, Observed::Stopped)]
#[case::running(&format!("printf '%s\\n' '{PRINTED}'"), Some(("200 OK", "OK")), Observed::Running(format!("{PRINTED}\n").into_bytes()))]
// Docker refuses a client version newer than its own with status 400 and these words (moby `daemon/server/middleware/version.go`), which
// decision 429 reads as a guest to replace.
#[case::outdated(
    &format!("printf '%s\\n' '{PRINTED}'"),
    Some(("400 Bad Request", r#"{"message":"client version 1.53 is too new. Maximum supported API version is 1.52"}"#)),
    Observed::Outdated
)]
#[tokio::test]
async fn a_guest_is_seen_from_its_status_and_its_dockers_answer(#[case] script: &str, #[case] answer: Option<(&str, &str)>, #[case] want: Observed) -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    // `colima` records its arguments and the variables decision 206 names.
    let (folder, invocation) = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" \"$COLIMA_HOME\" \"$DOCKER_CONFIG\" \"$PATH\" \"${{LIMA_HOME-none}}\" > '{}'\n{script}", seen.display()))?;
    let listener = answer.map(|_| fs_err::create_dir_all(folder.join("colima/zirbana")).and_then(|()| UnixListener::bind(endpoint(Os::Macos, &folder)))).transpose()?;
    let serving = async {
        if let (Some(listener), Some((status, body))) = (&listener, answer) {
            let mut lines = BufReader::new(time::timeout(Duration::from_secs(10), listener.accept()).await??.0).lines();
            while lines.next_line().await?.is_some_and(|line| !line.is_empty()) {}
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            lines.into_inner().into_inner().write_all(reply.as_bytes()).await?;
        }
        Ok::<_, Unseen>(())
    };
    let (observation, served) = tokio::join!(observed(&invocation, &folder, OsStr::new(PATH)), serving);
    served?;
    let ran = fs_err::tokio::read_to_string(&seen).await?;
    let [colima_home, docker_config] = invocation.environment.map(|(_, made)| made.display().to_string());
    assert_eq!(
        ran.lines().collect::<Vec<_>>(),
        [STATUS.join(" "), colima_home, docker_config, format!("{}:{PATH}", folder.join("bin").display()), "none".to_owned()],
        "decision 206: the status under the start's `COLIMA_HOME` and `DOCKER_CONFIG`, the engine's `bin/` first on `PATH`, and no `LIMA_HOME`"
    );
    assert_eq!(observation?, want, "what the status and Docker's answer show of the guest");
    Ok(())
}

#[tokio::test]
async fn a_status_that_ends_other_than_0_or_1_is_refused() -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let (folder, invocation) = stood_in(home.path(), "exit 2")?;
    let observation = observed(&invocation, &folder, OsStr::new(PATH)).await;
    assert_matches!(
        observation,
        Err(GuestError::Ended { command, status }) if command == STATUS.join(" ") && status.code() == Some(2),
        "`research/this-computer.md` 05[14]: a stopped profile's status exits 1, so another exit is Colima's own failure"
    );
    Ok(())
}

#[rstest]
#[case::started(Guest::Start)]
#[case::restarted(Guest::Restart)]
#[case::replaced(Guest::Replace)]
#[tokio::test]
async fn each_step_runs_in_turn(#[case] needed: Guest) -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let (folder, invocation) = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'", seen.display()))?;
    let planned = steps(needed, invocation.arguments.clone()).into_iter().map(|step| step.join(" ")).collect::<Vec<_>>();
    carried(needed, invocation, &folder, OsStr::new(PATH)).await?;
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?.lines().collect::<Vec<_>>(), planned, "{needed:?}: each step of `steps` in its order");
    Ok(())
}

#[tokio::test]
async fn a_refused_step_ends_the_rest() -> Result<(), Unseen> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let (folder, invocation) = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\nexit 3", seen.display()))?;
    let outcome = carried(Guest::Restart, invocation, &folder, OsStr::new(PATH)).await;
    // Decision 427: Colima's refusal, Apple's among them, fails the command with Colima's exit; decision 440: a restart stops the guest first.
    assert_matches!(outcome, Err(GuestError::Ended { command, status }) if command == "stop --profile zirbana" && status.code() == Some(3), "the stop's own exit");
    assert_eq!(fs_err::tokio::read_to_string(&seen).await?, "stop --profile zirbana\n", "no step after the refused one");
    Ok(())
}

#[tokio::test]
async fn an_archive_of_another_hash_leaves_nothing_in_the_folder() -> Result<(), Unseen> {
    const URL: &str = "https://download.docker.com/mac/static/stable/aarch64/docker-29.10.0.tgz";
    const PINNED: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    let folder = TempDir::new_in("/tmp")?;
    let fetch = installed(URL, PINNED, folder.path(), "bin/docker", Packed::Member("docker/docker")).await;
    assert_matches!(
        fetch,
        Err(Unfetched::Mismatch { url: URL, pinned: PINNED, found }) if found == "84025e01f7716eb8bd1064c49a9d2b3a38547fa963983e81017c73ee8c5d540b",
        "the SHA-256 of `docker-29.10.0.tgz.sha256` beside the archive, against a pin it differs from"
    );
    let mut left = fs_err::tokio::read_dir(folder.path().join("bin")).await?;
    assert_matches!(left.next_entry().await?.map(|entry| entry.file_name()), None, "nothing unpacked, and no partial file or receipt kept");
    Ok(())
}

#[tokio::test]
async fn a_program_at_its_pin_is_fetched_again_once_its_pin_changes() -> Result<(), Unseen> {
    /// A URL no fetch reaches, since `.invalid` names no host (RFC 6761).
    const NOWHERE: &str = "https://zirbana.invalid/docker.tgz";
    const CHANGED: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    let (url, pin) = pinned(include_str!("../../crates/drivers/src/docker/docker.pin"), env::consts::ARCH).ok_or(GuestError::Unpinned { program: "bin/docker" })?;
    let folder = TempDir::new_in("/tmp")?;
    let install = async |from, sha256| installed(from, sha256, folder.path(), "bin/docker", Packed::Member("docker/docker")).await;
    install(url, pin).await?;
    let (unchanged, changed) = (install(NOWHERE, pin).await, install(NOWHERE, CHANGED).await);
    let client = tokio::process::Command::new(folder.path().join("bin/docker")).arg("--version").stdin(Stdio::null()).output().await?;
    assert_matches!(unchanged, Ok(()), "decision 413: the program present is at its pin, so nothing is asked of {NOWHERE}");
    assert_matches!(changed, Err(Unfetched::Request(_)), "decision 413: a program of another pin is fetched again, here from {NOWHERE}");
    assert_eq!(client.stdout, b"Docker version 29.10.0, build fdd4b8e\n", "the program fetched first stays where a fetch fails");
    Ok(())
}

/// A home whose guest is deleted with its data when dropped.
struct Home(TempDir);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }

    /// Runs a program of the engine's `bin/` under the engine's `COLIMA_HOME` and `DOCKER_CONFIG`, its errors written where the case's are, and
    /// fails where it exits other than 0.
    fn ran<I>(&self, program: &str, arguments: I) -> Result<Output, Unseen>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let folder = self.folder();
        let output = Command::new(folder.join("bin").join(program))
            .args(arguments)
            .env("COLIMA_HOME", folder.join("colima"))
            .env("DOCKER_CONFIG", folder.join("docker"))
            .env("PATH", format!("{}:{PATH}", folder.join("bin").display()))
            .env_remove("LIMA_HOME")
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()?;
        output.status.exit_ok()?;
        Ok(output)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let fetched = fs_err::exists(self.folder().join("bin/colima")).map_err(Unseen::from);
        let deleted = fetched.and_then(|fetched| if fetched { self.ran("colima", ["delete", "--profile", "zirbana", "--force", "--data"]).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes its guest and its data: {deleted:?}");
    }
}

#[test]
fn the_guest_starts_restarts_and_is_replaced_under_its_home() -> Result<(), Unseen> {
    let home = Home(TempDir::new_in("/tmp")?);
    let (folder, path, began, mut log) = (home.folder(), OsStr::new(PATH), Instant::now(), io::stdout());
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (small, smaller) = (sized(2, 2 << 30), sized(1, 3 << 29));
    // What the planner makes of what the driver sees of the guest for `docker`, and that carried out.
    let planned = |docker: &Docker| Ok::<_, Unseen>(guest(docker, &runtime.block_on(observed(&invocation(docker, home.0.path()), &folder, path))?)?);
    let carry = |needed: Guest, docker: &Docker| runtime.block_on(carried(needed, invocation(docker, home.0.path()), &folder, path));
    // The first line a program of the engine's `bin/` printed.
    let printed = |program: &str, flag: &str| home.ran(program, [flag]).map(|output| String::from_utf8_lossy(&output.stdout).lines().next().map(str::to_owned));
    let _lock = runtime.block_on(locked(&folder))?;

    assert_eq!(planned(&small)?, Guest::Start, "decision 208: no guest runs under a new home");
    // Decisions 206, 413, and 414: the three programs arrive in `bin/` at their releases, Lima's sibling folders beside it, and each runs.
    runtime.block_on(prepared(&invocation(&small, home.0.path()), &folder))?;
    writeln!(log, "fetched in {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!(
        (printed("colima", "version")?, printed("limactl", "--version")?, printed("docker", "--version")?, fs_err::exists(folder.join("libexec/lima/lima-driver-krunkit"))?),
        (Some("colima version v0.10.3".to_owned()), Some("limactl version 2.3.0".to_owned()), Some("Docker version 29.10.0, build fdd4b8e".to_owned()), true),
        "each pinned release runs from the engine's folder"
    );

    // Decision 207: the guest starts at the size stated, and Docker answers at the engine's socket with the Docker Colima's image brings (decision 416).
    carry(Guest::Start, &small)?;
    writeln!(log, "started at 2 processors and 2 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!(planned(&small)?, Guest::Unchanged, "decision 210: a guest at its stated size runs on");
    let docker = reached(&endpoint(Os::Macos, &folder))?;
    assert_eq!(runtime.block_on(docker.version())?.version.as_deref(), Some("29.5.2"), "decision 416: the guest's own Docker");
    runtime.block_on(docker.create_volume(VolumeCreateRequest { name: Some("zirbana-trial-colima-kept".to_owned()), ..VolumeCreateRequest::default() }))?;

    // Decision 440: another stated size is a planned restart, a stop and then the engine's start, after which the guest reports that size.
    let restart = planned(&smaller)?;
    assert_eq!(restart, Guest::Restart, "decision 210: 1 processor and 1.5 GiB stated of a guest of 2 and 2 GiB");
    carry(restart, &smaller)?;
    writeln!(log, "restarted at 1 processor and 1.5 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!(planned(&smaller)?, Guest::Unchanged, "decision 210: the restarted guest reports 1 processor and 1610612736 bytes");

    // Decision 429: a replacement deletes the guest's system with its Docker data kept and starts it again, so a volume made before outlives it.
    carry(Guest::Replace, &smaller)?;
    writeln!(log, "replaced by {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!(planned(&smaller)?, Guest::Unchanged, "decision 429: the replaced guest at its stated size");
    let kept = runtime.block_on(reached(&endpoint(Os::Macos, &folder))?.inspect_volume("zirbana-trial-colima-kept"));
    assert_matches!(kept, Ok(volume) if volume.name == "zirbana-trial-colima-kept", "decision 429: the data disk holding `/var/lib/docker` outlives the replacement");
    Ok(())
}
