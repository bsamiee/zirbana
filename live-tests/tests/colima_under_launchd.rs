//! Trial [18] of `docs/ARCHITECTURE.md` section 09: Colima runs as the launchd agent of decision 209, `colima` with the arguments of the engine's
//! own start (decision 207) and `--foreground`, `RunAtLoad`, `KeepAlive` of `{ SuccessfulExit: false }`, and `COLIMA_HOME`, `DOCKER_CONFIG`, and
//! `PATH` of the engine's folder, in `gui/<uid>`, from the property list `zirbana_planner::supervisor::files` writes for a daemon of
//! that command and those variables. A `launchctl kill SIGKILL` of the agent leaves the guest running, since Lima's host agent holds a process
//! group of its own, and the run launchd starts in its place exits 0 with `already running, ignoring`. Before the kill, a reload of the agent
//! with another size (decision 440) stops the guest through launchd's `SIGTERM` and starts it at that size.
//!
//! The case fetches `colima`, `lima`, and the `docker` client at their pins into the engine's folder under a home of its own,
//! `zirbana-trial-colima-...` under `/tmp`, since Lima refuses a socket path past 104 bytes, and its guest is profile `zirbana` there at 2
//! processors and 2 GiB, then 1 processor and 1.5 GiB. Its agent is labelled `zirbana.zirbana-trial-colima.local.colima` and its property list
//! sits in that home, never in `~/Library/LaunchAgents`. On every path out it boots the agent out, then deletes the guest with its data and the
//! home, and every command it runs names that home, so the Mac's own Colima, Lima, Docker, and launchd jobs stay as they were.
//!
//! Steps a person runs on a Mac, which no case can, each under the home `/Users/Shared/zirbana-trial-colima-manual`, since macOS empties `/tmp`
//! at boot, with the property list this case writes for that home installed at mode 0600 as
//! `~/Library/LaunchAgents/zirbana.zirbana-trial-colima.local.colima.plist`:
//! 1. A restart: bootstrap the agent into `gui/$(id -u)`, wait for `keeping Colima in the foreground` in its log, restart the Mac, log in, and
//!    read `launchctl list zirbana.zirbana-trial-colima.local.colima`, the log, and `limactl list` with `LIMA_HOME` at
//!    `/Users/Shared/zirbana-trial-colima-manual/.zirbana/colima/_lima`: the log holds `interrupted by: terminated` from the shutdown, and the
//!    agent's run at login holds the guest `Running`
//! 2. Sleep and wake: with the agent holding a running guest, run `pmset sleepnow`, wake the Mac ten minutes on, and read `limactl list`, the
//!    agent's `PID` in `launchctl list`, `docker version` at `/Users/Shared/zirbana-trial-colima-manual/.zirbana/colima/zirbana/docker.sock`,
//!    and `date -u` inside the guest through `limactl shell colima-zirbana` beside the Mac's own
//! 3. Then `launchctl bootout gui/$(id -u)/zirbana.zirbana-trial-colima.local.colima`, remove the property list, run the case's `colima delete
//!    --profile zirbana --force --data` under that home's `COLIMA_HOME`, and remove the home

#![cfg(target_os = "macos")]

use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{self, Write as _};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::thread;

use serde_json::json;
use tempfile::TempDir;
use tokio::time::Instant;
use zirbana_document::{Daemon, Docker, Scope, decoded};
use zirbana_drivers::docker::colima::{observed, prepared};
use zirbana_planner::colima::{Guest, Invocation, Observed, guest, start};
use zirbana_planner::supervisor::{Own, Status, files, kept, status};
use zirbana_resolver::{Keep, Os, Resources, resolved};
use zirbana_types::{Name, Size};

/// The `PATH` a caller passes, holding none of the three programs, and launchd's own search path (decision 232).
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// A home whose guest is deleted with its data when dropped.
struct Home(TempDir);

impl Home {
    fn folder(&self) -> PathBuf { self.0.path().join(".zirbana") }
}

impl Drop for Home {
    fn drop(&mut self) {
        let folder = self.folder();
        let deleted = fs_err::exists(folder.join("bin/colima")).and_then(|fetched| {
            if fetched {
                Command::new(folder.join("bin/colima"))
                    .args(["delete", "--profile", "zirbana", "--force", "--data"])
                    .env("COLIMA_HOME", folder.join("colima"))
                    .env("DOCKER_CONFIG", folder.join("docker"))
                    .env("PATH", format!("{}:{PATH}", folder.join("bin").display()))
                    .env_remove("LIMA_HOME")
                    .stdin(Stdio::null())
                    .output()
                    .and_then(succeeded)
                    .map(drop)
            } else {
                Ok(())
            }
        });
        assert!(thread::panicking() || deleted.is_ok(), "the case deletes its guest and its data: {deleted:?}");
    }
}

/// The agent in its domain, booted out when dropped, which stops a guest its run holds before the home's guest is deleted.
struct Agent(String);

impl Drop for Agent {
    fn drop(&mut self) {
        // `bootout` of a job no longer loaded exits 3 or 113, and the case ends either way.
        let booted = Command::new("launchctl").args(["bootout", &self.0]).output();
        assert!(thread::panicking() || booted.is_ok(), "the case boots out {}: {booted:?}", self.0);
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

#[test]
fn a_killed_agent_leaves_its_guest_running_and_its_relaunch_ignores_it() -> io::Result<()> {
    const BACKEND: &str = "zirbana-trial-colima";
    /// The first reading that `holds` accepts, read once a second for at most `seconds`, or the last reading where none does.
    fn awaited<T>(seconds: u16, read: impl Fn() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
        let mut last = read()?;
        for _ in 0..seconds {
            if holds(&last) {
                break;
            }
            thread::sleep(Duration::from_secs(1));
            last = read()?;
        }
        Ok(last)
    }
    let home = Home(tempfile::Builder::new().prefix("zirbana-trial-colima-").tempdir_in("/tmp")?);
    let (folder, began, runtime, mut log) = (home.folder(), Instant::now(), tokio::runtime::Builder::new_current_thread().enable_all().build()?, io::stdout());
    // What a program printed, after it exited 0.
    let ran = |command: &mut Command| command.stdin(Stdio::null()).output().and_then(succeeded).and_then(|output| String::from_utf8(output.stdout).map_err(io::Error::other));
    // `docker` of `local` stating these processors and bytes, and the engine's `colima start` of it, on a Mac whose own size no step reads.
    let sized = |cpus: u16, memory: u64| Docker { cpus: NonZero::new(cpus), memory: NonZero::new(memory).map(Size), start: None };
    let invocation = |docker: &Docker| start(docker, NonZero::<usize>::MIN, NonZero::<u64>::MIN, home.0.path());
    let (small, smaller) = (sized(2, 2 << 30), sized(1, 3 << 29));
    let uid = ran(Command::new("id").arg("-u"))?.trim_end().to_owned();
    let label = format!("zirbana.{BACKEND}.local.colima");
    let file = home.0.path().join(format!("{label}.plist"));
    let output = kept(Scope::User, home.0.path(), Own::Log { name: &label });
    let job = Agent(format!("gui/{uid}/{label}"));
    // The agent of decision 209 for `docker`, as the daemon `colima` of the backend `zirbana-trial-colima` that `resolved` gives on a Mac: the
    // engine's `colima` with the engine's start and `--foreground`, and its two variables beside a `PATH` holding the engine's `bin/` first.
    let agent = |docker: &Docker| -> io::Result<Daemon<Keep, Scope>> {
        let Invocation { arguments, environment } = invocation(docker);
        let bin = folder.join("bin");
        let command = iter::once(bin.join("colima").display().to_string()).chain(arguments).chain(["--foreground".to_owned()]).collect::<Vec<_>>();
        let variables = environment.into_iter().map(|(name, value)| (name, value.display().to_string())).chain([("PATH", format!("{}:{PATH}", bin.display()))]).collect::<BTreeMap<_, _>>();
        let document = json!({
            "schema": env!("CARGO_PKG_VERSION"),
            "backend": BACKEND,
            "local": { "daemons": [{ "id": "daemon:colima", "command": command, "env": variables, "scope": "user" }] },
        });
        let resources = resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, Os::Macos).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
        let Resources { containers: _, daemons, instances: _ } = resources;
        <[_; 1]>::try_from(daemons).map(|[daemon]| daemon).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))
    };
    // The agent's property list for `docker` at mode 0600, bootstrapped into `gui/<uid>`.
    let bootstrapped = |docker: &Docker| {
        let rendered = files(Os::Macos, &Name::try_new(BACKEND).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?, &agent(docker)?, home.0.path())?;
        fs_err::write(&file, rendered.into_values().next().ok_or(io::ErrorKind::NotFound)?)?;
        fs_err::set_permissions(&file, Permissions::from_mode(0o600))?;
        ran(Command::new("launchctl").args([OsStr::new("bootstrap"), format!("gui/{uid}").as_ref(), file.as_os_str()])).map(drop)
    };
    // How many times the agent's log holds `phrase`.
    let said =
        |phrase: &str| io::Result::Ok(fs_err::read_to_string(&output).or_else(|error| if error.kind() == io::ErrorKind::NotFound { Ok(String::new()) } else { Err(error) })?.matches(phrase).count());
    // Lima's status of the guest, `colima-zirbana` under the engine's Lima folder.
    let instance = || {
        ran(Command::new(folder.join("bin/limactl")).args(["list", "--format", "{{.Status}}", "colima-zirbana"]).env("LIMA_HOME", folder.join("colima/_lima")).env("PATH", PATH))
            .map(|status| status.trim_end().to_owned())
    };
    // What `launchctl list` printed of the agent, read as its status (decision 233).
    let listed = || {
        let printed = Command::new("launchctl").args(["list", &label]).stdin(Stdio::null()).output()?;
        let exit = printed.status.code().ok_or_else(|| io::Error::other(format!("`launchctl list {label}` ended by a signal")))?;
        status(Os::Macos, &label, exit, str::from_utf8(&printed.stdout).map_err(io::Error::other)?).map_err(io::Error::other)
    };
    // What the driver sees of the guest for `docker`, reaching its Docker at the engine's socket, and what the planner makes of that.
    let seen = |docker: &Docker| runtime.block_on(observed(&invocation(docker), &folder, OsStr::new(PATH))).map_err(io::Error::other);
    let planned = |docker: &Docker| guest(docker, &seen(docker)?).map_err(io::Error::other);

    // Decisions 206, 413, and 414: no guest runs under a new home, and the three programs arrive in `bin/` at their releases.
    assert_matches!(seen(&small)?, Observed::Stopped, "decision 208: no guest runs under a new home");
    runtime.block_on(prepared(&invocation(&small), &folder)).map_err(io::Error::other)?;
    fs_err::create_dir_all(folder.join("logs"))?;
    writeln!(log, "fetched in {:.1} s", began.elapsed().as_secs_f64())?;

    // Decision 209: the agent's run starts the guest at the size stated and holds it in the foreground.
    bootstrapped(&small)?;
    assert_eq!(awaited(600, || said("keeping Colima in the foreground"), |held| *held == 1)?, 1, "the agent's first run holds its guest");
    assert_eq!((instance()?, planned(&small)?), ("Running".to_owned(), Guest::Unchanged), "decision 207: the agent's guest at 2 processors and 2 GiB");
    assert_matches!(listed()?, Status::Running { pid: _ }, "the agent's run holds its guest in the foreground");
    writeln!(log, "started by the agent by {:.1} s", began.elapsed().as_secs_f64())?;

    // Decision 440: a reload with another size, launchd's `bootout` sending `SIGTERM`, stops the guest, and the next bootstrap starts it at that size.
    let stopping = Instant::now();
    let booted = Command::new("launchctl").args(["bootout", &job.0]).stdin(Stdio::null()).output()?;
    let returned = stopping.elapsed();
    let (stopped, interrupted) = (awaited(60, instance, |status| status == "Stopped")?, said("interrupted by: terminated")?);
    writeln!(log, "bootout exited {} in {:.1} s, guest {stopped} by {:.1} s", booted.status, returned.as_secs_f64(), stopping.elapsed().as_secs_f64())?;
    assert_eq!((stopped.as_str(), interrupted), ("Stopped", 1), "launchd's `SIGTERM` reaches the agent's run, which stops the guest within `ExitTimeOut`");
    assert_eq!(awaited(10, listed, |status| *status == Status::Unloaded)?, Status::Unloaded, "the agent left `gui/<uid>`");
    bootstrapped(&smaller)?;
    assert_eq!(awaited(600, || said("keeping Colima in the foreground"), |held| *held == 2)?, 2, "the reloaded agent's run holds its guest");
    assert_eq!(planned(&smaller)?, Guest::Unchanged, "decision 440: the reloaded agent's guest at 1 processor and 1.5 GiB");
    let Status::Running { pid } = listed()? else { return Err(io::Error::other("the reloaded agent runs no process")) };
    writeln!(log, "reloaded at 1 processor and 1.5 GiB by {:.1} s, agent's pid {pid}", began.elapsed().as_secs_f64())?;

    // The claim: a `SIGKILL` of the agent leaves its guest running, and launchd's next run finds it running and exits 0.
    let killing = Instant::now();
    ran(Command::new("launchctl").args(["kill", "SIGKILL", &job.0]))?;
    let relaunched = awaited(30, listed, |status| matches!(status, Status::Exited { code: _ }))?;
    writeln!(log, "relaunch ended by {:.1} s after the kill", killing.elapsed().as_secs_f64())?;
    assert_eq!(
        (relaunched, said("already running, ignoring")?, said("keeping Colima in the foreground")?),
        (Status::Exited { code: 0 }, 1, 2),
        "launchd's run after the kill finds the guest running, says so, and exits 0 before the foreground wait"
    );
    assert_eq!((instance()?, planned(&smaller)?), ("Running".to_owned(), Guest::Unchanged), "the killed agent's guest runs on, and its Docker answers at the engine's socket");
    Ok(())
}
