//! Trial [19] of `docs/ARCHITECTURE.md` section 09: launchd keeps a daemon as `docs/DESIGN.md` section 08 states, from the property list
//! `zirbana_planner::supervisor::files` writes, at mode 0600, in each domain of decision 231, and restarts its job after an exit by
//! signal under `KeepAlive` of `{ SuccessfulExit: false }`, the `restart` a daemon takes by default. Each status is what `launchctl list`
//! printed, read by `zirbana_planner::supervisor::status` (decision 233).
//!
//! Every job is of the backend `zirbana-trial-launchd`, so its label and file are `zirbana.zirbana-trial-launchd.local.<name>`. A user-scope job
//! keeps its files under a home of the case's own, `zirbana-trial-launchd-...` in the temporary folder, and its property list in the user's
//! `~/Library/LaunchAgents`. A system-scope job takes its property list in `/Library/LaunchDaemons`, owned by root, and its log in
//! `/var/lib/zirbana/logs`, through `sudo`. Each case boots out its job and removes each file and folder it made, on every path out of it.
//!
//! Steps a person runs on a Mac, which no case can, each with an agent of label `zirbana-trial-launchd-manual`:
//! 1. A job in `user/<uid>` after a restart with no login: write the agent to `~/Library/LaunchAgents`, restart the Mac, log in at no console,
//!    reach it over SSH, and run `launchctl print user/$(id -u)/zirbana-trial-launchd-manual` and `launchctl list zirbana-trial-launchd-manual`,
//!    then `launchctl bootout user/$(id -u)/zirbana-trial-launchd-manual` and remove the file
//! 2. A calendar run missed while off: bootstrap into `gui/$(id -u)` an agent whose `StartCalendarInterval` names a minute five minutes on and
//!    whose program appends `date` to a file, shut the Mac down before that minute and start it after, log in, and read whether the file holds a
//!    line; then the same across sleep, where `launchd.plist(5)` states the missed run starts once at wake; then boot it out and remove its files

#![cfg(target_os = "macos")]

use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, iter};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{io, thread};

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_document::{Daemon, Scope, decoded};
use zirbana_planner::supervisor::{Own, Status, files, kept, prefixed, status};
use zirbana_resolver::{Keep, Resources, resolved};
use zirbana_types::{Name, Os};

const BACKEND: &str = "zirbana-trial-launchd";

/// A launchd domain of decision 231.
#[derive(Debug, Clone, Copy)]
enum Domain {
    /// The console user's login session.
    Gui,
    /// A user with no login session at the console.
    User,
    /// The system's, as root.
    System,
}

/// The user's id, the user's home, and a home of the case's own for every file of a user-scope job but its property list.
struct Here {
    uid: String,
    home: PathBuf,
    own: TempDir,
}

/// A job a case loads: booted out of its domain, and each file and folder the case made for it removed, when it drops.
struct Loaded {
    target: String,
    root: bool,
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
}

impl Drop for Loaded {
    fn drop(&mut self) {
        // `bootout` of a job that never loaded exits 3 or 113, and each removal stands either way.
        let booted = run(self.root, "launchctl", ["bootout", &self.target]);
        let removed = run(self.root, "rm", iter::once(Path::new("-f")).chain(self.files.iter().map(PathBuf::as_path))).and_then(succeeded);
        let emptied = self.folders.iter().rev().try_for_each(|folder| run(self.root, "rmdir", [folder]).and_then(succeeded).map(drop));
        match (booted, removed, emptied) {
            (Ok(_), Ok(_), Ok(())) => (),
            (booted, removed, emptied) => assert!(thread::panicking(), "the case removes {}: {booted:?} {removed:?} {emptied:?}", self.target),
        }
    }
}

/// Runs a program, as root through `sudo` where `root` holds.
fn run<A>(root: bool, program: &str, arguments: impl IntoIterator<Item = A>) -> io::Result<Output>
where A: AsRef<OsStr> {
    if root { Command::new("sudo").arg("-n").arg(program).args(arguments).output() } else { Command::new(program).args(arguments).output() }
}

/// The output of a program that exited 0, or its exit and output as an error.
fn succeeded(output: Output) -> io::Result<Output> {
    if output.status.success() {
        Ok(output)
    } else {
        Err(io::Error::other(format!("exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))))
    }
}

fn here() -> io::Result<Here> {
    #[expect(clippy::disallowed_methods, reason = "launchd reads an agent from the user's own `~/Library/LaunchAgents`, which no argument of a test carries")]
    let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let uid = String::from_utf8(succeeded(Command::new("id").arg("-u").output()?)?.stdout).map_err(io::Error::other)?.trim_end().to_owned();
    Ok(Here { uid, home, own: tempfile::Builder::new().prefix("zirbana-trial-launchd-").tempdir()? })
}

/// The daemon `name` of the backend `zirbana-trial-launchd` in `local` with this command and scope, as `resolved` gives it on a Mac.
fn daemon(name: &str, scope: &str, command: &[&str]) -> io::Result<Daemon<Keep, Scope>> {
    let document = json!({
        "schema": env!("CARGO_PKG_VERSION"),
        "backend": BACKEND,
        "local": { "daemons": [{ "id": format!("daemon:{name}"), "command": command, "scope": scope }] },
    });
    let resources = resolved(&decoded(document.to_string().as_bytes()).map_err(io::Error::other)?, Os::Macos).map_err(|refusals| io::Error::other(format!("{refusals:?}")))?;
    let Resources { containers: _, daemons, instances: _ } = resources;
    let [daemon] = <[_; 1]>::try_from(daemons).map_err(|daemons| io::Error::other(format!("one daemon resolved, where {} were", daemons.len())))?;
    Ok(daemon)
}

/// Writes the property list of a daemon at mode 0600 into its domain's folder, with the folders its job runs and logs in, and bootstraps it.
///
/// Returns the job's guard, its label, and what `launchctl bootstrap` ended with.
fn loaded(here: &Here, domain: Domain, daemon: &Daemon<Keep, Scope>) -> io::Result<(Loaded, String, Output)> {
    let label = format!("zirbana.{BACKEND}.local.{}", daemon.id.name);
    let rendered = files(Os::Macos, &prefixed(&Name::try_new(BACKEND).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?), daemon, here.own.path())?;
    let bytes = rendered.into_values().next().ok_or(io::ErrorKind::NotFound)?;
    let folder = kept(daemon.scope, here.own.path(), Own::Folder);
    let (root, target, file) = match domain {
        Domain::Gui => (false, format!("gui/{}", here.uid), here.home.join("Library/LaunchAgents")),
        Domain::User => (false, format!("user/{}", here.uid), here.home.join("Library/LaunchAgents")),
        Domain::System => (true, "system".to_owned(), PathBuf::from("/Library/LaunchDaemons")),
    };
    let file = file.join(format!("{label}.plist"));
    let folders = [folder.join("logs"), folder].into_iter().rev().filter_map(|made| fs_err::exists(&made).map(|held| (!held).then_some(made)).transpose());
    let folders = folders.collect::<io::Result<Vec<_>>>()?;
    let guard = Loaded { target: format!("{target}/{label}"), root, files: vec![file.clone(), kept(daemon.scope, here.own.path(), Own::Log { name: &label })], folders };
    if !guard.folders.is_empty() {
        succeeded(run(root, "mkdir", &guard.folders)?)?;
    }
    let written = here.own.path().join(format!("{label}.plist"));
    fs_err::write(&written, bytes)?;
    let owner = if root { ["-o", "root", "-g", "wheel"].as_slice() } else { [].as_slice() };
    succeeded(run(root, "install", iter::chain(["-m", "0600"], owner.iter().copied()).map(Path::new).chain([written.as_path(), file.as_path()]))?)?;
    let bootstrapped = run(root, "launchctl", [OsStr::new("bootstrap"), target.as_ref(), file.as_os_str()])?;
    Ok((guard, label, bootstrapped))
}

/// What `launchctl list <label>` printed of a job in its domain, read as its status.
fn listed(root: bool, label: &str) -> io::Result<Status> {
    let output = run(root, "launchctl", ["list", label])?;
    let exit = output.status.code().ok_or_else(|| io::Error::other(format!("`launchctl list {label}` ended by a signal")))?;
    status(Os::Macos, label, exit, str::from_utf8(&output.stdout).map_err(io::Error::other)?).map_err(io::Error::other)
}

/// The first reading that `holds` accepts, read once a second for at most `seconds`, or the last reading where none does.
fn awaited<T>(seconds: u8, mut read: impl FnMut() -> io::Result<T>, holds: impl Fn(&T) -> bool) -> io::Result<T> {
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

#[rstest]
#[case::the_console_user_s_login_session(Domain::Gui, "gui", "user")]
#[case::a_user_with_no_login_session_at_the_console(Domain::User, "user", "user")]
#[case::the_system_as_root(Domain::System, "system", "system")]
fn a_property_list_of_mode_0600_loads_and_runs_in_each_domain(#[case] domain: Domain, #[case] name: &str, #[case] scope: &str) -> io::Result<()> {
    let here = here()?;
    let (_guard, label, bootstrapped) = loaded(&here, domain, &daemon(name, scope, &["/bin/sleep", "600"])?)?;
    assert!(bootstrapped.status.success(), "`launchctl bootstrap` of {label} into {domain:?} exited {}: {}", bootstrapped.status, String::from_utf8_lossy(&bootstrapped.stderr));
    let reading = awaited(10, || listed(matches!(domain, Domain::System), &label), |status| matches!(status, Status::Running { pid: _ }))?;
    assert_matches!(reading, Status::Running { pid: _ }, "{label} in {domain:?} runs its program, as `launchctl list` prints it");
    Ok(())
}

#[rstest]
#[case::killed("killed", "echo ran; kill -KILL $$", 2, Status::Signalled { signal: const { NonZero::new(9).unwrap() } })]
#[case::terminated("terminated", "echo ran; kill -TERM $$", 2, Status::Signalled { signal: const { NonZero::new(15).unwrap() } })]
#[case::failed("failed", "echo ran; exit 3", 2, Status::Exited { code: 3 })]
#[case::finished("finished", "echo ran; exit 0", 1, Status::Exited { code: 0 })]
fn a_job_kept_on_failure_restarts_after_a_signal_or_a_code_and_never_after_success(#[case] name: &str, #[case] script: &str, #[case] runs: usize, #[case] last: Status) -> io::Result<()> {
    // launchd spawns a job at most once in 10 seconds (`launchd.plist(5)` on `ThrottleInterval`), so 20 seconds after the first run hold a second.
    let here = here()?;
    let (_guard, label, bootstrapped) = loaded(&here, Domain::Gui, &daemon(name, "user", &["/bin/sh", "-c", script])?)?;
    assert!(bootstrapped.status.success(), "`launchctl bootstrap` of {label} exited {}: {}", bootstrapped.status, String::from_utf8_lossy(&bootstrapped.stderr));
    let log = kept(Scope::User, here.own.path(), Own::Log { name: &label });
    let counted = || Ok(fs_err::read_to_string(&log).or_else(|error| if error.kind() == io::ErrorKind::NotFound { Ok(String::new()) } else { Err(error) })?.lines().count());
    let ran = awaited(20, counted, |ran| *ran > 1)?;
    let reading = awaited(5, || listed(false, &label), |status| !matches!(status, Status::Running { pid: _ }))?;
    assert_eq!((ran.min(2), reading), (runs, last), "{label} running `{script}` ran {ran} times by its log, and `launchctl list` printed its last end");
    Ok(())
}
