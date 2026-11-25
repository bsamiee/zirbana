//! The supervisor driver, row 03 of `docs/ARCHITECTURE.md` section 02.2: the files and jobs of a host's daemons.
//!
//! It reads them for `planned` under launchd on a Mac and systemd on Linux, and changes them as each change of that plan states.
//!
//! A change of system scope reads, writes, and drives its files and jobs through `sudo -n`, and its failure names the command with `sudo -n`
//! (decision 418). launchd and systemd are driven as their own programs, `launchctl` and `systemctl`, since no crate drives either, and
//! `systemctl --user` reaches the user's manager at `/run/user/<uid>` whatever the caller's environment holds.

use core::num::ParseIntError;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io::{self, IsTerminal as _};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::time::Instant;
use zirbana_document::{Daemon, Scope};
use zirbana_planner::supervisor::{Act, Change, Own, ParseStatusError, Status, folder, kept, prefixed, status};
use zirbana_resolver::{Keep, Os};
use zirbana_types::Name;

/// What a host's supervisor or a file of it fails at, naming the command that ran.
#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error("`{command}` could not run")]
    Run { command: String, source: io::Error },
    #[error(transparent)]
    File(io::Error),
    #[error("`{command}` exited {}: {}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))]
    Failed { command: String, output: Output },
    #[error(transparent)]
    Status(#[from] ParseStatusError),
}

/// Every file of an environment's daemons its host's supervisor reads, with its bytes, and the status of each job its supervisor lists.
///
/// Each is under the prefix `zirbana.<backend>.<environment>.` (decisions 240 and 431), a job by its name and scope. Files are read from the
/// supervisor's folder and the engine's `daemons` folder of each scope. A supervisor is read where it runs: systemd's system manager where
/// `/run/systemd/system` exists, a user's manager where its socket under `/run/user/<uid>` does, and on a Mac the user's domain always and the
/// system's where a held file or one of `wanted` is of system scope, since only root lists it. A unit whose `NeedDaemonReload` is set, or that a
/// drop-in under its scope's folder changes, as `systemctl edit` writes, is left out of the files, so the plan reads its bytes as differing
/// (decision 235).
pub async fn observed(os: Os, home: &Path, backend: &Name, environment: &Name, wanted: &[Daemon<Keep, Scope>]) -> Result<(BTreeMap<PathBuf, Vec<u8>>, BTreeMap<(String, Scope), Status>), JobError> {
    let prefix = prefixed(backend, environment);
    let mut held = BTreeMap::new();
    for place in [Scope::User, Scope::System].into_iter().flat_map(|scope| [folder(os, scope, home), kept(scope, home, Own::Folder).join("daemons")]) {
        let mut entries = match fs_err::tokio::read_dir(&place).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            entries => entries.map_err(JobError::File)?,
        };
        while let Some(entry) = entries.next_entry().await.map_err(JobError::File)? {
            if entry.file_type().await.map_err(JobError::File)?.is_file() && entry.file_name().to_str().is_some_and(|name| name.starts_with(&prefix)) {
                // A file of mode 0600 under a root's folder is read as root.
                let bytes = match fs_err::tokio::read(entry.path()).await {
                    Err(error) if error.kind() == io::ErrorKind::PermissionDenied => succeeded(ran(command(true, "cat").arg(entry.path()), None).await?)?.stdout,
                    bytes => bytes.map_err(JobError::File)?,
                };
                held.insert(entry.path(), bytes);
            }
        }
    }
    let mut loaded = BTreeMap::new();
    for scope in [Scope::User, Scope::System] {
        let read = match (os, scope) {
            (Os::Macos, Scope::User) => true,
            (Os::Macos, Scope::System) => held.keys().any(|path| !path.starts_with(home)) || wanted.iter().any(|daemon| daemon.scope == Scope::System),
            (Os::Linux, Scope::User) => fs_err::tokio::try_exists(runtime().join("systemd/private")).await.map_err(JobError::File)?,
            (Os::Linux, Scope::System) => fs_err::tokio::try_exists("/run/systemd/system").await.map_err(JobError::File)?,
        };
        if !read {
            continue;
        }
        let listing = match os {
            Os::Macos => ran(command(scope == Scope::System, "launchctl").arg("list"), None).await?,
            Os::Linux => ran(systemctl(scope).args(["list-units", "--type=service", "--all", "--plain", "--no-legend", "--full", &format!("{prefix}*")]), None).await?,
        };
        let listed = String::from_utf8_lossy(&succeeded(listing)?.stdout)
            .lines()
            .filter_map(|line| line.split_whitespace().find(|word| word.starts_with(&prefix)))
            .map(|name| name.strip_suffix(".service").unwrap_or(name).to_owned())
            .collect::<BTreeSet<_>>();
        // On systemd each held unit is read beside each listed one, for the properties that tell its bytes from those its manager runs.
        let mine = folder(os, scope, home);
        let units = match os {
            Os::Linux => held.keys().filter_map(|path| path.strip_prefix(&mine).ok()?.to_str()?.strip_suffix(".service").map(str::to_owned)).collect(),
            Os::Macos => BTreeSet::new(),
        };
        for name in listed.union(&units) {
            let (exit, output) = reading(os, scope, name).await?;
            if listed.contains(name) {
                loaded.insert((name.clone(), scope), status(os, name, exit, &output)?);
            }
            let drop_ins = output.lines().filter_map(|line| line.strip_prefix("DropInPaths=")).flat_map(str::split_whitespace);
            if output.lines().any(|line| line == "NeedDaemonReload=yes") || drop_ins.map(Path::new).any(|path| path.starts_with(&mine)) {
                held.remove(&mine.join(format!("{name}.service")));
            }
        }
    }
    Ok((held, loaded))
}

/// The status of a daemon's job, as `launchctl list <label>` (decision 233) or `systemctl show <unit>` (decision 421) prints it.
pub async fn observed_status(os: Os, scope: Scope, name: &str) -> Result<Status, JobError> {
    let (exit, output) = reading(os, scope, name).await?;
    Ok(status(os, name, exit, &output)?)
}

/// Whether a timer is loaded under a scope's supervisor.
///
/// On a Mac it is where `launchctl list <label>` reads as any status but unloaded (decision 233), a calendar job that never ran printing its
/// `LastExitStatus` as 0, and on Linux where its timer unit is active, as the `enable --now` of its load leaves it (decision 489), a manager that
/// does not answer holding none.
pub async fn timed(os: Os, scope: Scope, name: &str) -> Result<bool, JobError> {
    match os {
        Os::Macos => Ok(observed_status(os, scope, name).await? != Status::Unloaded),
        Os::Linux => Ok(ran(systemctl(scope).args(["is-active", "--quiet", &format!("{name}.timer")]), None).await?.1.status.success()),
    }
}

/// Carries out one change of a host's daemons in its scope's domain (decisions 234, 239, 405, 430, and 431).
///
/// Each file is written by rename at mode 0600, a unit at 0644 since systemd reads no secret from it. launchd boots out a job while `bootout`
/// exits 0 or 36, for at most the `ExitTimeOut` of its property list on disk and a second more, after which launchd has killed it, until it exits
/// 3 or 113, and loads a job by `bootstrap`, with `enable` before it for a property list in the supervisor's folder, which a domain loads at login
/// or boot, and never for one in the engine's own (section 08.2 row 01). A user's job on a Mac takes `gui/<uid>` where the user owns
/// `/dev/console` and `user/<uid>` otherwise (decision 231). systemd takes `revert`, dropping any drop-in a person made, `daemon-reload`, and
/// `reenable`, which links a unit with an `[Install]` section and unlinks one without, then `restart`, a reload resetting the count of its starts
/// first, and a timer, as `tend`'s, `daemon-reload` and `enable --now`, `restart` on a reload, and `disable --now` on a removal, never its service
/// (decision 489). A removal stops its job, removes its files, reloads its manager, and resets a job it still lists as failed, so the manager
/// collects it.
pub async fn changed(os: Os, home: &Path, Change { name, scope, act }: &Change) -> Result<(), JobError> {
    let (root, none) = (*scope == Scope::System, BTreeMap::new());
    let (written, removed) = match act {
        Act::Load(files) | Act::Reload(files) | Act::Write(files) => (files, BTreeSet::new()),
        Act::Unchanged => return Ok(()),
        Act::Remove(files) => (&none, files.clone()),
    };
    let job = written.keys().chain(&removed).find(|path| path.extension().is_some_and(|extension| extension == "plist" || extension == "service"));
    let target = match (os, scope) {
        (Os::Macos, Scope::System) => Some(format!("system/{name}")),
        (Os::Macos, Scope::User) => {
            let uid = rustix::process::getuid().as_raw();
            let console = fs_err::tokio::metadata("/dev/console").await.map_err(JobError::File)?.uid();
            Some(format!("{}/{uid}/{name}", if console == uid { "gui" } else { "user" }))
        }
        (Os::Linux, Scope::User | Scope::System) => None,
    };
    if let (Some(target), Act::Reload(_) | Act::Remove(_)) = (&target, act) {
        // launchd kills a job the `ExitTimeOut` of its list after `bootout` asks it to stop, 10 seconds where no list on disk states one, as the
        // engine writes a stop of no `within`.
        let seconds = match job {
            Some(file) => {
                let (command, output) = ran(command(root, "plutil").args(["-extract", "ExitTimeOut", "raw", "-o", "-"]).arg(file), None).await?;
                match (output.status.success(), String::from_utf8_lossy(&output.stdout).trim().parse::<u64>()) {
                    (true, Ok(seconds)) => seconds,
                    (false, Ok(_) | Err(ParseIntError { .. })) => 10,
                    (true, Err(ParseIntError { .. })) => return Err(JobError::Failed { command, output }),
                }
            }
            None => 10,
        };
        let until = Instant::now() + Duration::from_secs(seconds + 1);
        loop {
            let (command, output) = ran(command(root, "launchctl").args(["bootout", target]), None).await?;
            match output.status.code() {
                Some(3 | 113) => break,
                Some(0 | 36) if Instant::now() < until => tokio::time::sleep(Duration::from_millis(100)).await,
                _ => return Err(JobError::Failed { command, output }),
            }
        }
    }
    for (path, bytes) in written {
        // The bytes go to a file beside the path, at its mode, then by rename in place of it (rule 09 of section 02).
        let script = r#"mkdir -p "${1%/*}" && umask 077 && cat > "$1.new" && chmod "$2" "$1.new" && mv -f "$1.new" "$1""#;
        let mode = if path.extension().is_some_and(|extension| extension == "service") { "0644" } else { "0600" };
        succeeded(ran(command(root, "sh").args([OsStr::new("-c"), OsStr::new(script), OsStr::new("sh"), path.as_os_str(), OsStr::new(mode)]), Some(bytes)).await?)?;
    }
    if !written.is_empty() {
        succeeded(ran(command(root, "mkdir").arg("-p").arg(kept(*scope, home, Own::Folder).join("logs")), None).await?)?;
    }
    // A change whose files hold a timer drives the timer, and never the service it starts (decision 489).
    let timer = written.keys().chain(&removed).any(|path| path.extension().is_some_and(|extension| extension == "timer"));
    let unit = format!("{name}.{}", if timer { "timer" } else { "service" });
    let steps: &[&[&str]] = match (act, os, timer) {
        (Act::Load(_), Os::Linux, false) => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit], &["restart", &unit]],
        (Act::Reload(_), Os::Linux, false) => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit], &["reset-failed", &unit], &["restart", &unit]],
        (Act::Write(_), Os::Linux, false) => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit]],
        (Act::Remove(_), Os::Linux, false) => &[&["stop", &unit]],
        (Act::Load(_), Os::Linux, true) => &[&["daemon-reload"], &["enable", "--now", &unit]],
        (Act::Reload(_), Os::Linux, true) => &[&["daemon-reload"], &["restart", &unit]],
        (Act::Write(_), Os::Linux, true) => &[&["daemon-reload"]],
        (Act::Remove(_), Os::Linux, true) => &[&["disable", "--now", &unit]],
        (Act::Load(_) | Act::Reload(_) | Act::Write(_) | Act::Remove(_), Os::Macos, _) | (Act::Unchanged, Os::Macos | Os::Linux, _) => &[],
    };
    for arguments in steps {
        let (command, output) = ran(systemctl(*scope).args(*arguments), None).await?;
        // A unit no manager holds has nothing to stop.
        if !(output.status.success() || matches!((*arguments, output.status.code()), (["stop", _], Some(5)))) {
            return Err(JobError::Failed { command, output });
        }
    }
    if let (Some(target), Some(file), Act::Load(_) | Act::Reload(_)) = (&target, job, act) {
        let domain = target.rsplit_once('/').map_or(target.as_str(), |(domain, _)| domain);
        if file.starts_with(folder(os, *scope, home)) {
            succeeded(ran(command(root, "launchctl").args(["enable", target]), None).await?)?;
        }
        succeeded(ran(command(root, "launchctl").args([OsStr::new("bootstrap"), OsStr::new(domain), file.as_os_str()]), None).await?)?;
    }
    if !removed.is_empty() {
        succeeded(ran(command(root, "rm").arg("-f").args(&removed), None).await?)?;
    }
    if let (Act::Remove(_), Os::Linux) = (act, os) {
        succeeded(ran(systemctl(*scope).arg("daemon-reload"), None).await?)?;
        let listed = succeeded(ran(systemctl(*scope).args(["list-units", "--type=service", "--all", "--plain", "--no-legend", "--full", &unit]), None).await?)?;
        if listed.stdout.split(u8::is_ascii_whitespace).any(|word| word == unit.as_bytes()) {
            succeeded(ran(systemctl(*scope).args(["reset-failed", &unit]), None).await?)?;
        }
    }
    Ok(())
}

/// What a job's supervisor prints of its status, with its exit, an exit by a signal read as -1, which no reading takes as its own: `launchctl
/// list <label>`, or `systemctl show` of the properties of decision 421 beside `NeedDaemonReload` and `DropInPaths`.
async fn reading(os: Os, scope: Scope, name: &str) -> Result<(i32, String), JobError> {
    let (_, output) = match os {
        Os::Macos => ran(command(scope == Scope::System, "launchctl").args(["list", name]), None).await?,
        Os::Linux => {
            let properties = ["MainPID", "ExecMainCode", "ExecMainStatus", "NeedDaemonReload", "DropInPaths"].map(|property| format!("--property={property}"));
            ran(systemctl(scope).arg("show").args(properties).arg(format!("{name}.service")), None).await?
        }
    };
    Ok((output.status.code().unwrap_or(-1), String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// The folder of the user's own manager and bus, `/run/user/<uid>`.
fn runtime() -> PathBuf { PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw())) }

/// A program run as root through `sudo` where `root` holds, `sudo -n` with no terminal, and as the caller otherwise.
fn command(root: bool, program: &str) -> Command {
    let mut command = Command::new(if root { "sudo" } else { program });
    if root {
        // With no terminal no one answers a password prompt (decision 418).
        if !io::stdin().is_terminal() {
            command.arg("-n");
        }
        command.arg(program);
    }
    command
}

/// `systemctl` of a scope's manager: as root under system scope, and with `--user` and the user's runtime folder under user scope.
fn systemctl(scope: Scope) -> Command {
    let mut command = command(scope == Scope::System, "systemctl");
    if scope == Scope::User {
        command.arg("--user").env("XDG_RUNTIME_DIR", runtime());
    }
    command
}

/// Runs a command with `input` on its standard input, and returns its text, `sudo -n` included, beside what it ended with.
async fn ran(command: &mut Command, input: Option<&[u8]>) -> Result<(String, Output), JobError> {
    let std = command.as_std();
    let text = core::iter::once(std.get_program()).chain(std.get_args()).map(|word| word.display().to_string()).collect::<Vec<_>>().join(" ");
    let spawn = |source| JobError::Run { command: text.clone(), source };
    command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = command.spawn().map_err(spawn)?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(bytes).await.map_err(spawn)?;
    }
    let output = child.wait_with_output().await.map_err(spawn)?;
    Ok((text, output))
}

/// The output of a program that exited 0, or its failure naming its command.
fn succeeded((command, output): (String, Output)) -> Result<Output, JobError> { if output.status.success() { Ok(output) } else { Err(JobError::Failed { command, output }) } }
