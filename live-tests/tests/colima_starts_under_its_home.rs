//! Colima on a Mac (decisions 206 to 210, 413 to 416, 426, 429, and 440): the engine fetches `colima`, `lima`, and the `docker` client at their
//! pinned releases with each SHA-256 checked into its own folder, a second command waits on the first one's lock of `colima/start.lock`, a guest
//! is seen as stopped, running, or running a Docker that refuses the engine's API version, and the engine starts its guest at the size the planner
//! states, restarts it at another, and replaces its system with its Docker data kept.
//!
//! The observation cases run a stand-in `colima`, a shell script that records what it was run with, and a stand-in Docker on the engine's socket,
//! a Unix listener that answers one request. The guest case runs the real programs under a home of its own, a temporary folder under `/tmp`, since
//! Lima refuses a socket path past 104 bytes, so profile `zirbana` sits under `<home>/.zirbana/colima` and nowhere else, and it runs at 2
//! processors and 2 GiB, then 1 processor and 1.5 GiB. It deletes that guest and its data on every path out, and it leaves the Mac's own Colima,
//! Lima, and Docker settings as it found them, since every command it runs names that home.

use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;

use bollard::models::VolumeCreateRequest;
use rstest::rstest;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixListener;
use tokio::time::{Instant, timeout};
use zirbana_document::Docker;
use zirbana_drivers::docker::colima::{GuestError, carried, locked, observed};
use zirbana_drivers::docker::reached;
use zirbana_drivers::fetch::{self, Packed, installed};
use zirbana_planner::access::endpoint;
use zirbana_planner::colima::{Guest, Invocation, Observed, guest, start};
use zirbana_resolver::Os;
use zirbana_types::Size;

/// The `PATH` a caller passes, holding none of the three programs, so `colima` finds `limactl` and `docker` in the engine's `bin/` alone.
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Colima's status of a running guest of 2 processors and 2 GiB, as `colima status --json` prints it.
const PRINTED: &str = r#"{"display_name":"colima [profile=zirbana]","runtime":"docker","cpu":2,"memory":2147483648,"disk":107374182400}"#;

/// `docker` of `local` stating these processors and bytes.
fn sized(cpus: u16, memory: u64) -> Docker { Docker { cpus: NonZero::new(cpus), memory: NonZero::new(memory).map(Size), start: None } }

/// The engine's `colima start` of `docker` for a home, on a Mac whose own size no case reads, since each states both.
fn invocation(docker: &Docker, home: &Path) -> Invocation { start(docker, NonZero::<usize>::MIN, NonZero::<u64>::MIN, home) }

#[tokio::test]
async fn a_second_command_waits_on_the_first_ones_lock() -> io::Result<()> {
    let folder = TempDir::new_in("/tmp")?;
    let first = locked(folder.path()).await?;
    let waited = timeout(Duration::from_secs(3), locked(folder.path())).await;
    assert!(waited.is_err(), "decision 415: a second command waits while the first holds `colima/start.lock`");
    drop(first);
    timeout(Duration::from_secs(3), locked(folder.path())).await.map_err(io::Error::other)?.map(drop)
}

/// The engine's folder under `home`, holding a stand-in `colima` that runs `script`, and empty `limactl` and `docker`, so no fetch runs.
fn stood_in(home: &Path, script: &str) -> io::Result<PathBuf> {
    let folder = home.join(".zirbana");
    fs_err::create_dir_all(folder.join("bin"))?;
    fs_err::write(folder.join("bin/colima"), format!("#!/bin/sh\n{script}\n"))?;
    fs_err::set_permissions(folder.join("bin/colima"), Permissions::from_mode(0o755))?;
    ["bin/limactl", "bin/docker"].into_iter().try_for_each(|program| fs_err::write(folder.join(program), ""))?;
    Ok(folder)
}

#[rstest]
// Colima's status exits 1 where no guest runs, and the driver asks Docker nothing.
#[case::stopped("exit 1", None)]
#[case::running(&format!("printf '%s\\n' '{PRINTED}'"), Some(("200 OK", "OK")))]
// Docker refuses a client version newer than its own with status 400 and these words (moby `daemon/server/middleware/version.go`).
#[case::outdated(&format!("printf '%s\\n' '{PRINTED}'"), Some(("400 Bad Request", r#"{"message":"client version 1.53 is too new. Maximum supported API version is 1.52"}"#)))]
#[tokio::test]
async fn a_guest_is_seen_from_its_status_and_its_dockers_answer(#[case] script: &str, #[case] answer: Option<(&str, &str)>) -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    // `colima` records its arguments and the variables decision 206 names.
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" \"$COLIMA_HOME\" \"$DOCKER_CONFIG\" \"$PATH\" \"${{LIMA_HOME-none}}\" > '{}'\n{script}", seen.display()))?;
    let listener = answer.map(|_| fs_err::create_dir_all(folder.join("colima/zirbana")).and_then(|()| UnixListener::bind(endpoint(Os::Macos, &folder)))).transpose()?;
    let serving = async {
        if let (Some(listener), Some((status, body))) = (&listener, answer) {
            let mut lines = BufReader::new(timeout(Duration::from_secs(10), listener.accept()).await.map_err(io::Error::other)??.0).lines();
            while lines.next_line().await?.is_some_and(|line| !line.is_empty()) {}
            let reply = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            lines.into_inner().into_inner().write_all(reply.as_bytes()).await?;
        }
        io::Result::Ok(())
    };
    let invocation = invocation(&Docker::default(), home.path());
    let (observation, served) = tokio::join!(observed(&invocation, &folder, OsStr::new(PATH)), serving);
    served?;
    let ran = fs_err::read_to_string(&seen)?;
    let bin = folder.join("bin");
    assert_eq!(
        ran.lines().collect::<Vec<_>>(),
        ["status --json --profile zirbana", &folder.join("colima").display().to_string(), &folder.join("docker").display().to_string(), &format!("{}:{PATH}", bin.display()), "none"],
        "decision 206: the status of profile `zirbana` under the engine's `COLIMA_HOME` and `DOCKER_CONFIG`, its `bin/` first on `PATH`, and no `LIMA_HOME`"
    );
    match answer {
        None => assert_matches!(observation, Ok(Observed::Stopped), "no guest runs"),
        Some(("200 OK", _)) => assert_matches!(observation, Ok(Observed::Running(printed)) if printed == format!("{PRINTED}\n").into_bytes(), "a running guest's status"),
        Some(_) => assert_matches!(observation, Ok(Observed::Outdated), "decision 429: a running guest whose Docker refuses API 1.53"),
    }
    Ok(())
}

#[rstest]
// Decision 440: a planned restart stops the guest, then runs the engine's start.
#[case::restarted(Guest::Restart, "", &["stop --profile zirbana"], None)]
// Decision 429: a replacement deletes the guest with no prompt and its data kept, then runs the engine's start.
#[case::replaced(Guest::Replace, "", &["delete --profile zirbana --force"], None)]
// Decision 427: Colima's refusal, Apple's among them, fails the command with Colima's exit, and no later step runs.
#[case::refused(Guest::Restart, "exit 3", &["stop --profile zirbana"], Some(3))]
#[tokio::test]
async fn each_step_runs_in_turn_and_a_refused_one_ends_the_rest(#[case] needed: Guest, #[case] then: &str, #[case] before: &[&str], #[case] refused: Option<i32>) -> io::Result<()> {
    let home = TempDir::new_in("/tmp")?;
    let seen = home.path().join("seen");
    let folder = stood_in(home.path(), &format!("printf '%s\\n' \"$*\" >> '{}'\n{then}", seen.display()))?;
    let start = invocation(&sized(2, 2 << 30), home.path());
    let started = start.arguments.join(" ");
    let outcome = carried(needed, start, &folder, OsStr::new(PATH)).await;
    let ran = fs_err::read_to_string(&seen)?;
    match refused {
        None => {
            assert_matches!(outcome, Ok(()), "{needed:?}");
            assert_eq!(ran.lines().collect::<Vec<_>>(), [before, &[started.as_str()]].concat(), "{needed:?}: each step, then the engine's start as `start` gave it");
        }
        Some(code) => {
            assert_matches!(outcome, Err(GuestError::Ended { command, status }) if command == before.join(" ") && status.code() == Some(code), "{needed:?}");
            assert_eq!(ran.lines().collect::<Vec<_>>(), before, "{needed:?}: no step after the refused one");
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_archive_of_another_hash_leaves_nothing_in_the_folder() -> io::Result<()> {
    const URL: &str = "https://download.docker.com/mac/static/stable/aarch64/docker-29.10.0.tgz";
    const PINNED: &str = "0000000000000000000000000000000000000000000000000000000000000000";
    let folder = TempDir::new_in("/tmp")?;
    let fetch = installed(URL, PINNED, folder.path(), "bin/docker", Packed::Member("docker/docker")).await;
    assert_matches!(
        fetch,
        Err(fetch::Unfetched::Mismatch { url: URL, pinned: PINNED, found }) if found == "84025e01f7716eb8bd1064c49a9d2b3a38547fa963983e81017c73ee8c5d540b",
        "the SHA-256 of `docker-29.10.0.tgz.sha256` beside the archive, against a pin it differs from"
    );
    let left = fs_err::read_dir(folder.path().join("bin"))?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(left, Vec::<OsString>::new(), "nothing unpacked and no partial file kept");
    Ok(())
}

/// A home whose guest is deleted with its data when dropped.
struct Home(TempDir);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }

    /// Runs a program of the engine's `bin/` under the engine's `COLIMA_HOME` and `DOCKER_CONFIG`.
    fn ran<I>(&self, program: &str, arguments: I) -> io::Result<Output>
    where I: IntoIterator<Item: AsRef<OsStr>> {
        let folder = self.folder();
        Command::new(folder.join("bin").join(program))
            .args(arguments)
            .env("COLIMA_HOME", folder.join("colima"))
            .env("DOCKER_CONFIG", folder.join("docker"))
            .env("PATH", format!("{}:{PATH}", folder.join("bin").display()))
            .stdin(Stdio::null())
            .output()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let fetched = fs_err::exists(self.folder().join("bin/colima"));
        let deleted = fetched.and_then(|fetched| if fetched { self.ran("colima", ["delete", "--profile", "zirbana", "--force", "--data"]).and_then(succeeded).map(drop) } else { Ok(()) });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes its guest and its data: {deleted:?}");
    }
}

/// The output of a program that exited 0, or its exit and output as an error.
fn succeeded(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

/// The first line a program printed.
fn printed(output: &Output) -> String { String::from_utf8_lossy(&output.stdout).lines().next().unwrap_or_default().to_owned() }

#[tokio::test]
async fn the_guest_starts_restarts_and_is_replaced_under_its_home() -> io::Result<()> {
    let home = Home(TempDir::new_in("/tmp")?);
    let (folder, path, began, mut log) = (home.folder(), OsStr::new(PATH), Instant::now(), io::stdout());
    let (small, smaller) = (sized(2, 2 << 30), sized(1, 3 << 29));
    // What the guest is, and what the planner makes of it for `docker`, then that carried out.
    let planned = async |docker: &Docker| {
        let observation = observed(&invocation(docker, home.0.path()), &folder, path).await.map_err(io::Error::other)?;
        let needed = guest(docker, &observation).map_err(io::Error::other)?;
        io::Result::Ok((observation, needed))
    };
    let carry = async |needed: Guest, docker: &Docker| carried(needed, invocation(docker, home.0.path()), &folder, path).await.map_err(io::Error::other);
    let _lock = locked(&folder).await?;

    // Decisions 206, 413, and 414: the three programs arrive in `bin/` at their releases, Lima's sibling folders beside it, and each runs.
    let (_, first) = planned(&small).await?;
    writeln!(log, "fetched and observed in {:.1} s", began.elapsed().as_secs_f64())?;
    let [colima, lima, client] =
        [("colima", "version"), ("limactl", "--version"), ("docker", "--version")].map(|(program, flag)| home.ran(program, [flag]).and_then(succeeded).map(|output| printed(&output)));
    assert_eq!(
        (colima?, lima?, client?, fs_err::exists(folder.join("libexec/lima/lima-driver-krunkit"))?),
        ("colima version v0.10.3".to_owned(), "limactl version 2.3.0".to_owned(), "Docker version 29.10.0, build fdd4b8e".to_owned(), true),
        "each pinned release runs from the engine's folder"
    );
    assert_eq!(first, Guest::Start, "decision 208: no guest runs under a new home");

    // Decision 207: the guest starts at the size stated, and Docker answers at the engine's socket with the Docker Colima's image brings (decision 416).
    carry(first, &small).await?;
    writeln!(log, "started at 2 processors and 2 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!(planned(&small).await?.1, Guest::Unchanged, "decision 210: a guest at its stated size runs on");
    let docker = reached(&endpoint(Os::Macos, &folder)).map_err(io::Error::other)?;
    assert_eq!(docker.version().await.map_err(io::Error::other)?.version.as_deref(), Some("29.5.2"), "decision 416: the guest's own Docker");
    docker.create_volume(VolumeCreateRequest { name: Some("zirbana-trial-colima-kept".to_owned()), ..VolumeCreateRequest::default() }).await.map_err(io::Error::other)?;

    // Decision 440: another stated size is a planned restart, a stop and then the engine's start, after which the guest reports that size.
    let (_, restart) = planned(&smaller).await?;
    assert_eq!(restart, Guest::Restart, "decision 210: 1 processor and 1.5 GiB stated of a guest of 2 and 2 GiB");
    carry(restart, &smaller).await?;
    writeln!(log, "restarted at 1 processor and 1.5 GiB by {:.1} s", began.elapsed().as_secs_f64())?;
    let (status, settled) = planned(&smaller).await?;
    assert_matches!(&status, Observed::Running(status) if str::from_utf8(status).is_ok_and(|status| status.contains(r#""cpu":1,"memory":1610612736,"#)), "the restarted guest's status");
    assert_eq!(settled, Guest::Unchanged, "decision 210: the restarted guest at its stated size");

    // Decision 429: a replacement deletes the guest's system with its Docker data kept and starts it again, so a volume made before outlives it.
    carry(Guest::Replace, &smaller).await?;
    writeln!(log, "replaced by {:.1} s", began.elapsed().as_secs_f64())?;
    assert_eq!(planned(&smaller).await?.1, Guest::Unchanged, "decision 429: the replaced guest at its stated size");
    let kept = reached(&endpoint(Os::Macos, &folder)).map_err(io::Error::other)?.inspect_volume("zirbana-trial-colima-kept").await;
    assert_matches!(kept, Ok(volume) if volume.name == "zirbana-trial-colima-kept", "decision 429: the data disk holding `/var/lib/docker` outlives the replacement");
    Ok(())
}
