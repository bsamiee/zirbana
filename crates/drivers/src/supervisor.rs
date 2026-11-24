//! The supervisor driver, row 03 of `docs/ARCHITECTURE.md` section 02.2: the files and jobs of a host's daemons.
//!
//! It reads them for `planned` under launchd on a Mac and systemd on Linux, and changes them as each change of that plan states.
//!
//! A path under the user's home is the user's, and any other is the system's, which the driver reads, writes, and drives through `sudo -n`
//! (decision 418). launchd and systemd are driven as their own programs, `launchctl` and `systemctl`, since no crate drives either.

use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use zirbana_document::Scope;
use zirbana_planner::supervisor::{Change, Own, ParseStatusError, Status, folder, kept, prefixed, status, unit_status};
use zirbana_resolver::Os;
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

/// Every file of an environment's daemons its host's supervisor reads, with its bytes, and each name the supervisor lists as loaded.
///
/// Both are those under the prefix `zirbana.<backend>.<environment>.` (decisions 240 and 431).
/// Files are read from the supervisor's folder and the engine's `daemons` folder of each scope, and a unit whose `NeedDaemonReload` is set is left
/// out, so the plan reads its bytes as differing (decision 235). launchd lists the jobs of the user's own domain.
pub async fn observed(os: Os, home: &Path, backend: &Name, environment: &Name) -> Result<(BTreeMap<PathBuf, Vec<u8>>, BTreeSet<String>), JobError> {
    let prefix = prefixed(backend, environment);
    // Each file in a folder whose name begins with the prefix, where a folder that does not exist holds none.
    let files = async |place: &Path| {
        let mut entries = match fs_err::tokio::read_dir(place).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            entries => entries.map_err(JobError::File)?,
        };
        let mut files = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(JobError::File)? {
            if entry.file_type().await.map_err(JobError::File)?.is_file() && entry.file_name().to_str().is_some_and(|name| name.starts_with(&prefix)) {
                files.push(entry.path());
            }
        }
        Ok::<_, JobError>(files)
    };
    let mut held = BTreeMap::new();
    for (scope, place) in [Scope::User, Scope::System].into_iter().flat_map(|scope| [(scope, folder(os, scope, home)), (scope, kept(scope, home, Own::Folder).join("daemons"))]) {
        for path in files(&place).await? {
            let stale = match (os, path.file_name().and_then(OsStr::to_str).and_then(|name| name.strip_suffix(".service"))) {
                (Os::Linux, Some(unit)) => succeeded(shown(scope, unit, &["NeedDaemonReload"]).await?)?.stdout.trim_ascii_end() == b"NeedDaemonReload=yes",
                (Os::Linux, None) | (Os::Macos, _) => false,
            };
            if !stale {
                let bytes = succeeded(ran(scope == Scope::System, &[OsStr::new("cat"), path.as_os_str()], None).await?)?.stdout;
                held.insert(path, bytes);
            }
        }
    }
    let listed = match os {
        Os::Macos => succeeded(ran(false, &[OsStr::new("launchctl"), OsStr::new("list")], None).await?)?,
        Os::Linux => {
            let pattern = format!("{prefix}*");
            let arguments = ["list-units", "--all", "--plain", "--no-legend", "--full", &pattern].map(OsStr::new);
            let user = succeeded(ran(false, &[[OsStr::new("systemctl"), OsStr::new("--user")].as_slice(), &arguments].concat(), None).await?)?;
            let system = succeeded(ran(false, &[[OsStr::new("systemctl")].as_slice(), &arguments].concat(), None).await?)?;
            Output { stdout: [user.stdout, system.stdout].concat(), ..user }
        }
    };
    let loaded = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().find(|word| word.starts_with(&prefix)))
        .map(|name| name.strip_suffix(".service").unwrap_or(name).to_owned())
        .collect();
    Ok((held, loaded))
}

/// The status of a daemon's job, as `launchctl list <label>` (decision 233) or `systemctl show <unit>` (decision 421) prints it.
pub async fn observed_status(os: Os, scope: Scope, name: &str) -> Result<Status, JobError> {
    let (_, output) = match os {
        Os::Macos => ran(scope == Scope::System, &[OsStr::new("launchctl"), OsStr::new("list"), OsStr::new(name)], None).await?,
        Os::Linux => shown(scope, name, &["MainPID", "ExecMainCode", "ExecMainStatus"]).await?,
    };
    // An exit by a signal holds no code, which each reading refuses as an exit other than its own.
    let (exit, text) = (output.status.code().unwrap_or(-1), String::from_utf8_lossy(&output.stdout));
    Ok(match os {
        Os::Macos => status(name, exit, &text),
        Os::Linux => unit_status(&format!("{name}.service"), exit, &text),
    }?)
}

/// Carries out one change of a host's daemons: each file written at mode 0600 and the job loaded, reloaded, or left, or the job unloaded and each
/// file removed (decisions 234, 239, 405, and 430).
///
/// launchd loads a job by `enable` then `bootstrap`, after `bootout` runs while it exits 36 and until it exits 3 or 113 where a job is loaded, and
/// a manual job is `disable`d (section 08.2 row 01). systemd reads each written file at `daemon-reload`, starts a loaded job by `enable` then
/// `restart`, and restarts a reloaded one with no `enable`. A job takes the domain of its file's folder, and a user's job on a Mac takes
/// `gui/<uid>` where the user owns `/dev/console` and `user/<uid>` otherwise (decision 231).
pub async fn changed(os: Os, home: &Path, change: &Change) -> Result<(), JobError> {
    let none = (BTreeMap::new(), BTreeSet::new());
    let (name, written, removed, step) = match change {
        Change::Load { name, files } => (name, files, &none.1, Step::Load),
        Change::Reload { name, files } => (name, files, &none.1, Step::Reload),
        Change::Write { name, files } => (name, files, &none.1, Step::Write),
        Change::Unchanged { name: _ } => return Ok(()),
        Change::Remove { name, files } => (name, &none.0, files, Step::Remove),
    };
    let rooted = |path: &Path| !path.starts_with(home);
    let job = written.keys().chain(removed).find(|path| path.starts_with(folder(os, Scope::User, home)) || path.starts_with(folder(os, Scope::System, home)));
    let scope = if job.is_some_and(|path| rooted(path)) { Scope::System } else { Scope::User };
    // A folder takes the mode of its parent's umask and a file 0600 however it was held, its bytes streamed to `cat` (rule 09 of section 02).
    for (path, bytes) in written {
        let script = r#"mkdir -p "${1%/*}" && umask 077 && cat > "$1" && chmod 0600 "$1""#;
        succeeded(ran(rooted(path), &[OsStr::new("sh"), OsStr::new("-c"), OsStr::new(script), OsStr::new("sh"), path.as_os_str()], Some(bytes)).await?)?;
    }
    if !written.is_empty() {
        let logs = kept(scope, home, Own::Folder).join("logs");
        succeeded(ran(scope == Scope::System, &[OsStr::new("mkdir"), OsStr::new("-p"), logs.as_os_str()], None).await?)?;
    }
    // `systemctl` of the job's scope, `--user` under user scope and as root under system scope, where stopping a unit no manager holds is no
    // failure.
    let systemctl = async |arguments: &[&str]| {
        let argv = iter::once("systemctl").chain((scope == Scope::User).then_some("--user")).chain(arguments.iter().copied());
        let (command, output) = ran(scope == Scope::System, &argv.map(OsStr::new).collect::<Vec<_>>(), None).await?;
        match (arguments, output.status.code()) {
            (_, Some(0)) | (["stop", _], Some(5)) => Ok(()),
            _ => Err(JobError::Failed { command, output }),
        }
    };
    match os {
        Os::Macos => {
            let domain = match scope {
                Scope::System => "system".to_owned(),
                Scope::User => {
                    let uid = rustix::process::getuid().as_raw();
                    let console = fs_err::tokio::metadata("/dev/console").await.map_err(JobError::File)?.uid();
                    format!("{}/{uid}", if console == uid { "gui" } else { "user" })
                }
            };
            let (target, root) = (format!("{domain}/{name}"), scope == Scope::System);
            let mut gone = match step {
                Step::Reload | Step::Remove => false,
                Step::Load | Step::Write => true,
            };
            while !gone {
                let (command, output) = ran(root, &[OsStr::new("launchctl"), OsStr::new("bootout"), OsStr::new(&target)], None).await?;
                gone = match output.status.code() {
                    Some(3 | 113) => true,
                    Some(0 | 36) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        false
                    }
                    _ => return Err(JobError::Failed { command, output }),
                };
            }
            let commands: &[&[&OsStr]] = match (step, job) {
                (Step::Load | Step::Reload, Some(file)) => &[&[OsStr::new("enable"), OsStr::new(&target)], &[OsStr::new("bootstrap"), OsStr::new(&domain), file.as_os_str()]],
                (Step::Write, _) => &[&[OsStr::new("disable"), OsStr::new(&target)]],
                (Step::Load | Step::Reload, None) | (Step::Remove, _) => &[],
            };
            for arguments in commands {
                succeeded(ran(root, &[&[OsStr::new("launchctl")], *arguments].concat(), None).await?)?;
            }
        }
        Os::Linux => {
            let unit = format!("{name}.service");
            let steps: &[&[&str]] = match step {
                Step::Load => &[&["daemon-reload"], &["enable", &unit], &["restart", &unit]],
                Step::Reload => &[&["daemon-reload"], &["restart", &unit]],
                Step::Write => &[&["daemon-reload"]],
                Step::Remove if job.is_some() => &[&["disable", "--now", &unit]],
                Step::Remove => &[&["stop", &unit]],
            };
            for arguments in steps {
                systemctl(arguments).await?;
            }
        }
    }
    let (system_files, user_files) = removed.iter().map(AsRef::<OsStr>::as_ref).partition::<Vec<_>, _>(|path| rooted(Path::new(path)));
    for (system, paths) in [(true, system_files), (false, user_files)] {
        if !paths.is_empty() {
            succeeded(ran(system, &[[OsStr::new("rm"), OsStr::new("-f")].as_slice(), &paths].concat(), None).await?)?;
        }
    }
    if matches!(os, Os::Linux) && step == Step::Remove && job.is_some() {
        systemctl(&["daemon-reload"]).await?;
    }
    Ok(())
}

/// What a change does to a job, apart from its files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Load,
    Reload,
    Write,
    Remove,
}

/// What `systemctl show` prints of these properties of a unit.
async fn shown(scope: Scope, name: &str, properties: &[&str]) -> Result<(String, Output), JobError> {
    let unit = format!("{name}.service");
    let scoped = (scope == Scope::User).then_some("--user");
    let argv = iter::once("systemctl").chain(scoped).chain(["show"]).chain(properties.iter().flat_map(|property| ["--property", property])).chain([unit.as_str()]);
    ran(false, &argv.map(OsStr::new).collect::<Vec<_>>(), None).await
}

/// Runs a program, as root through `sudo -n` where `root` holds, with `input` on its standard input, and returns its command's text beside what
/// it ended with.
async fn ran(root: bool, argv: &[&OsStr], input: Option<&[u8]>) -> Result<(String, Output), JobError> {
    let command = argv.iter().map(|argument| argument.display().to_string()).collect::<Vec<_>>().join(" ");
    let spawn = |source| JobError::Run { command: command.clone(), source };
    let (program, arguments) = argv.split_first().ok_or_else(|| spawn(io::ErrorKind::InvalidInput.into()))?;
    let mut process = if root { Command::new("sudo") } else { Command::new(program) };
    if root {
        process.arg("-n").arg(program);
    }
    process.args(arguments).stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let mut child = process.spawn().map_err(spawn)?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(bytes).await.map_err(spawn)?;
    }
    Ok((command.clone(), child.wait_with_output().await.map_err(spawn)?))
}

/// The output of a program that exited 0, or its failure naming its command.
fn succeeded((command, output): (String, Output)) -> Result<Output, JobError> { if output.status.success() { Ok(output) } else { Err(JobError::Failed { command, output }) } }
