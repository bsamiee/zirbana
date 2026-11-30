#![cfg(target_os = "macos")]

use core::num::NonZero;
use core::{assert_matches, iter};
use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{io, thread};

use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use zirbana_document::{Daemon, Name, Os, Scope};
use zirbana_plan::Keep;
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_planner::supervisor::{Status, files, prefixed, shown, tend, timer};

use crate::support::{awaited, daemon, succeeded};

const BACKEND: &str = "zirbana-trial-launchd";

#[derive(Debug, Clone, Copy)]
enum Domain {
    Gui,
    User,
    System,
}

struct Here {
    uid: String,
    home: PathBuf,
    own: TempDir,
}

struct Loaded {
    target: String,
    root: bool,
    files: Vec<PathBuf>,
    folders: Vec<PathBuf>,
}

impl Drop for Loaded {
    fn drop(&mut self) {
        let booted = run(self.root, "launchctl", ["bootout", &self.target]);
        let removed = run(self.root, "rm", iter::once(Path::new("-f")).chain(self.files.iter().map(PathBuf::as_path))).and_then(succeeded);
        let emptied = self.folders.iter().rev().try_for_each(|folder| run(self.root, "rmdir", [folder]).and_then(succeeded).map(drop));
        match (booted, removed, emptied) {
            (Ok(_), Ok(_), Ok(())) => (),
            (booted, removed, emptied) => assert!(thread::panicking(), "the case removes {}: {booted:?} {removed:?} {emptied:?}", self.target),
        }
    }
}

fn run<A>(root: bool, program: &str, arguments: impl IntoIterator<Item = A>) -> io::Result<Output>
where A: AsRef<OsStr> {
    if root { Command::new("sudo").arg("-n").arg(program).args(arguments).output() } else { Command::new(program).args(arguments).output() }
}

fn here() -> io::Result<Here> {
    #[expect(clippy::disallowed_methods, reason = "launchd reads an agent from the user's own `~/Library/LaunchAgents`, which no argument of a test carries")]
    let home = std::env::home_dir().ok_or(io::ErrorKind::NotFound)?;
    let uid = String::from_utf8(succeeded(Command::new("id").arg("-u").output()?)?.stdout).map_err(io::Error::other)?.trim_end().to_owned();
    Ok(Here { uid, home, own: tempfile::Builder::new().prefix("zirbana-trial-launchd-").tempdir()? })
}

fn loaded(here: &Here, domain: Domain, daemon: &Daemon<Keep, Scope>) -> io::Result<(Loaded, String, Output)> {
    let label = format!("zirbana.{BACKEND}.local.{}", daemon.id.name());
    let rendered =
        files(Os::Macos, &prefixed(&Name::try_new(BACKEND).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?), daemon, here.own.path()).map_err(io::Error::other)?;
    let bytes = rendered.into_values().next().ok_or(io::ErrorKind::NotFound)?;
    let folder = kept(EngineHome::new(daemon.scope, here.own.path()), Own::Folder);
    let (root, target, file) = match domain {
        Domain::Gui => (false, format!("gui/{}", here.uid), here.home.join("Library/LaunchAgents")),
        Domain::User => (false, format!("user/{}", here.uid), here.home.join("Library/LaunchAgents")),
        Domain::System => (true, "system".to_owned(), PathBuf::from("/Library/LaunchDaemons")),
    };
    let file = file.join(format!("{label}.plist"));
    let folders = [folder.join("logs"), folder].into_iter().rev().filter_map(|made| fs_err::exists(&made).map(|held| (!held).then_some(made)).transpose());
    let folders = folders.collect::<io::Result<Vec<_>>>()?;
    let guard = Loaded { target: format!("{target}/{label}"), root, files: vec![file.clone(), kept(EngineHome::new(daemon.scope, here.own.path()), Own::Log { name: &label })], folders };
    if !guard.folders.is_empty() {
        succeeded(run(root, "mkdir", &guard.folders)?)?;
    }
    let written = here.own.path().join(format!("{label}.plist"));
    fs_err::write(&written, &bytes.bytes)?;
    let owner = if root { ["-o", "root", "-g", "wheel"].as_slice() } else { [].as_slice() };
    succeeded(run(root, "install", iter::chain(["-m", "0600"], owner.iter().copied()).map(Path::new).chain([written.as_path(), file.as_path()]))?)?;
    let bootstrapped = run(root, "launchctl", [OsStr::new("bootstrap"), target.as_ref(), file.as_os_str()])?;
    Ok((guard, label, bootstrapped))
}

fn listed(root: bool, label: &str) -> io::Result<Status> {
    let output = run(root, "launchctl", ["list", label])?;
    let exit = output.status.code().ok_or_else(|| io::Error::other(format!("`launchctl list {label}` ended by a signal")))?;
    let listed = str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    Ok(shown(Os::Macos, label, exit.cast_unsigned(), listed).map_err(io::Error::other)?.status)
}

#[rstest]
#[case::the_console_user_s_login_session(Domain::Gui, "gui", "user")]
#[case::a_user_with_no_login_session_at_the_console(Domain::User, "user", "user")]
#[case::the_system_as_root(Domain::System, "system", "system")]
fn a_property_list_of_mode_0600_loads_and_runs_in_each_domain(#[case] domain: Domain, #[case] name: &str, #[case] scope: &str) -> io::Result<()> {
    let here = here()?;
    let (_guard, label, bootstrapped) = loaded(&here, domain, &daemon(Os::Macos, BACKEND, &json!([{ "id": format!("daemon:{name}"), "command": ["/bin/sleep", "600"], "scope": scope }]))?)?;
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
    let here = here()?;
    let (_guard, label, bootstrapped) = loaded(&here, Domain::Gui, &daemon(Os::Macos, BACKEND, &json!([{ "id": format!("daemon:{name}"), "command": ["/bin/sh", "-c", script], "scope": "user" }]))?)?;
    assert!(bootstrapped.status.success(), "`launchctl bootstrap` of {label} exited {}: {}", bootstrapped.status, String::from_utf8_lossy(&bootstrapped.stderr));
    let log = kept(EngineHome::User(here.own.path()), Own::Log { name: &label });
    let counted = || Ok(fs_err::read_to_string(&log).or_else(|error| if error.kind() == io::ErrorKind::NotFound { Ok(String::new()) } else { Err(error) })?.lines().count());
    let ran = awaited(20, counted, |ran| *ran > 1)?;
    let reading = awaited(5, || listed(false, &label), |status| !matches!(status, Status::Running { pid: _ }))?;
    assert_eq!((ran.min(2), reading), (runs, last), "{label} running `{script}` ran {ran} times by its log, and `launchctl list` printed its last end");
    Ok(())
}

#[rstest]
#[case::the_console_user_s_login_session("gui")]
#[case::a_user_with_no_login_session_at_the_console("user")]
fn the_timer_runs_its_copy_and_once_its_engine_folder_is_gone_removes_itself_at_its_next_start(#[case] domain: &str) -> io::Result<()> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let here = here()?;
    let home = here.own.path();
    let (label, target) = (tend(EngineHome::User(home)), format!("{domain}/{}", here.uid));
    let rendered = timer(Os::Macos, EngineHome::User(home)).map_err(io::Error::other)?;
    let [(file, bytes)] = <[_; 1]>::try_from(rendered.into_iter().collect::<Vec<_>>()).map_err(|files| io::Error::other(format!("one property list, not {files:?}")))?;
    let (copy, said) = (kept(EngineHome::User(home), Own::Engine { version: VERSION }), home.join("said"));
    for folder in [copy.parent(), file.parent()] {
        fs_err::create_dir_all(folder.ok_or(io::ErrorKind::NotFound)?)?;
    }
    fs_err::write(&copy, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", said.display()))?;
    fs_err::set_permissions(&copy, Permissions::from_mode(0o755))?;
    fs_err::write(&file, &bytes.bytes)?;
    let _guard = Loaded { target: format!("{target}/{label}"), root: false, files: vec![file.clone()], folders: Vec::new() };
    succeeded(run(false, "launchctl", [OsStr::new("bootstrap"), OsStr::new(&target), file.as_os_str()])?)?;
    let fired = || succeeded(run(false, "launchctl", ["kickstart", &format!("{target}/{label}")])?);
    fired()?;
    let read = || fs_err::read_to_string(&said).or_else(|error| if error.kind() == io::ErrorKind::NotFound { Ok(String::new()) } else { Err(error) });
    let printed = awaited(10, read, |text| !text.is_empty())?;
    fs_err::remove_dir_all(kept(EngineHome::User(home), Own::Folder))?;
    fired()?;
    let printing = || Ok(run(false, "launchctl", ["print", &format!("{target}/{label}")])?.status.code());
    let loaded = awaited(10, printing, |code| *code != Some(0))?;
    let mut left = fs_err::read_dir(home)?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    left.sort();
    assert_eq!(printed, format!("tend\n--home\n{}\n", home.display()), "with its copy present {label} in {target} runs it as `tend --home <home>`");
    assert_eq!(
        (loaded, fs_err::exists(&file)?, left),
        (Some(113), false, ["Library", "said"].map(OsString::from).to_vec()),
        "with its engine folder gone one start of {label} in {target} leaves no loaded job, no list, and no folder launchd made for its log"
    );
    Ok(())
}
