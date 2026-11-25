//! The supervisor driver, row 03 of `docs/ARCHITECTURE.md` section 02.2: the files and jobs of a host's daemons.
//!
//! It reads them for `planned` under launchd on a Mac and systemd on Linux, and changes them as each change of that plan states, on this
//! computer or on a machine over its one SSH connection, one driver over either host's commands and files (gap 04.6 row 06 of
//! `docs/research/phase-07-plan.md`).
//!
//! A change of system scope reads, writes, and drives its files and jobs through `sudo -n`, and its failure names the command with `sudo -n`
//! (decision 418). launchd and systemd are driven as their own programs, `launchctl` and `systemctl`, since no crate drives either, and
//! `systemctl --user` reaches the user's manager at `/run/user/<uid>` whatever the caller's environment holds.

use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::{NonZero, ParseIntError};
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::Permissions;
use std::io::{self, IsTerminal as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};

use futures::future::{self, Either};
use hmac_sha256::Hash;
use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::HOST;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use rustix::fs::Access;
use rustix::io::Errno;
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant, MissedTickBehavior};
use zirbana_document::{Binary, Daemon, Program, Scope};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::supervisor::{Act, Change, ParseStatusError, Status, disabled, folder, path, prefixed, status, uploaded};
use zirbana_types::{ExecProbe, Http, HttpPath, HttpProbe, Name, Os, Ready, TcpProbe};

use crate::ssh::{self, Machine, MachineError, Ran};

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
    #[error(transparent)]
    Machine(#[from] MachineError),
    /// A daemon the engine loaded whose probe did not pass in time, with what its last try met.
    #[error("daemon `{name}` did not pass its probe within {within} s")]
    Unready { name: String, within: i64, source: Missed },
}

/// What the last try of a daemon's probe met.
#[derive(Debug, thiserror::Error)]
pub enum Missed {
    /// An answer of `{ http }` at or past 400.
    #[error("its port {port} answered {status}")]
    Answered { port: NonZero<u16>, status: StatusCode },
    /// A connection refused, an exchange that failed, or a try past its second.
    #[error("its port {port} gave no answer")]
    Unanswered { port: NonZero<u16>, source: io::Error },
    /// A command of `{ exec }` that exited other than 0, ran past the time `within` left, or never ran.
    #[error(transparent)]
    Command(Box<JobError>),
}

/// Where the driver's commands run and its files sit: this computer, or a machine over its connection.
///
/// On a machine every command runs on an exec channel, and every file of root's is read and written through `sudo -n`.
#[derive(Debug, Clone, Copy)]
pub enum On<'machine> {
    Here,
    Machine(&'machine Machine),
}

/// Waits for a daemon the engine just loaded on its host to pass its probe, as `name` of `scope` (decision 225).
///
/// It tries at the start of each second until the probe passes or `within` ends, as decision 223 rules a container's probe. `{ tcp }` and
/// `{ http }` reach the port on the host's loopback, at `127.0.0.1` and then `[::1]`, as decision 459 binds a kept port at both, here by a
/// connect and on a machine through a channel of its connection, each try within a second: `{ tcp }` passes on a connection accepted, and
/// `{ http }` on an answer below 400, no redirect followed. `{ exec }` runs its command on the host under the daemon's scope, as root under
/// system scope, along the `PATH` of decision 232, within the time `within` has left, and passes on exit 0. `notify`, which systemd awaits
/// itself, waits for nothing, as does an `{ http }` naming no port, which the resolver refuses on a daemon.
///
/// # Errors
/// The probe not passing once `within` ends, with what its last try met.
pub async fn answered(on: On<'_>, os: Os, scope: Scope, name: &str, ready: &Ready) -> Result<(), JobError> {
    /// How long one try of a port may take, and how long the engine waits from the start of one try to the start of the next.
    const TRY: Duration = Duration::from_secs(1);
    /// One try within a second of `port` on the host's loopback: a connection for `{ tcp }`, and for `{ http }` an answer below 400 to a `GET`
    /// of `path`, with a `Host` of the address it reached.
    async fn reached(on: On<'_>, port: NonZero<u16>, path: Option<&HttpPath>) -> Result<(), Missed> {
        let unanswered = |source| Missed::Unanswered { port, source };
        let [v4, v6] = [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].map(|address| SocketAddr::new(address, port.get()));
        let tried = async {
            match on {
                On::Here => {
                    let stream = TcpStream::connect(&[v4, v6][..]).await.map_err(unanswered)?;
                    let at = stream.peer_addr().map_err(unanswered)?;
                    exchanged(stream, at, port, path).await
                }
                // A channel the server could not connect is refused as one, so `[::1]` is tried where `127.0.0.1` holds no listener.
                On::Machine(machine) => {
                    let opened = match ssh::direct(machine, v4).await {
                        Err(russh::Error::ChannelOpenFailure(_)) => ssh::direct(machine, v6).await.map(|stream| (stream, v6)),
                        opened => opened.map(|stream| (stream, v4)),
                    };
                    let (stream, at) = opened.map_err(|source| unanswered(io::Error::other(source)))?;
                    exchanged(stream, at, port, path).await
                }
            }
        };
        match time::timeout(TRY, tried).await {
            Ok(tried) => tried,
            Err(Elapsed { .. }) => Err(unanswered(io::ErrorKind::TimedOut.into())),
        }
    }
    /// The exchange of one try over a stream to the probed port: none for `{ tcp }`, and a `GET` of `path` for `{ http }` passing below 400.
    async fn exchanged<S>(stream: S, at: SocketAddr, port: NonZero<u16>, path: Option<&HttpPath>) -> Result<(), Missed>
    where S: AsyncRead + AsyncWrite + Unpin + Send + 'static {
        let failed = |source: hyper::Error| Missed::Unanswered { port, source: io::Error::other(source) };
        let Some(path) = path else { return Ok(()) };
        let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(failed)?;
        let request = Request::get(path.as_ref()).header(HOST, at.to_string()).body(Empty::<Bytes>::new()).map_err(|source| Missed::Unanswered { port, source: io::Error::other(source) })?;
        // A daemon that closes once it answered ends the connection before the answer is read, which then holds it, and a connection that
        // failed names why no answer came.
        let answer = match future::select(pin!(sender.send_request(request)), pin!(connection)).await {
            Either::Left((answer, _)) => answer,
            Either::Right((closed, answer)) => answer.await.map_err(|unanswered| closed.err().unwrap_or(unanswered)),
        };
        let status = answer.map_err(failed)?.status();
        if status.as_u16() < 400 { Ok(()) } else { Err(Missed::Answered { port, status }) }
    }
    let within = match ready {
        Ready::Tcp(TcpProbe { tcp: _, within }) | Ready::Http(HttpProbe { http: _, within }) | Ready::Exec(ExecProbe { exec: _, within }) => within.seconds(),
        Ready::Notify => return Ok(()),
    };
    let ends = Instant::now() + Duration::from_secs(within.unsigned_abs());
    let mut ticks = time::interval(TRY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let missed = match ready {
            Ready::Tcp(TcpProbe { tcp, within: _ }) => reached(on, *tcp, None).await,
            Ready::Http(HttpProbe { http: Http { port: Some(port), path }, within: _ }) => reached(on, *port, Some(path)).await,
            Ready::Exec(ExecProbe { exec, within: _ }) => {
                let mut command = command(on, scope == Scope::System, "env");
                command.arg(format!("PATH={}", path(os))).args(exec.iter());
                let spoken = spoken(&command);
                let failed = |failed| Err(Missed::Command(Box::new(failed)));
                match time::timeout_at(ends.max(Instant::now() + TRY), ran(on, &mut command, None)).await {
                    Ok(Ok((_, output))) if output.status.success() => Ok(()),
                    Ok(Ok((command, output))) => failed(JobError::Failed { command, output }),
                    Ok(Err(unrun)) => failed(unrun),
                    Err(Elapsed { .. }) => failed(JobError::Run { command: spoken, source: io::ErrorKind::TimedOut.into() }),
                }
            }
            Ready::Http(HttpProbe { http: Http { port: None, path: _ }, within: _ }) | Ready::Notify => Ok(()),
        };
        match missed {
            Ok(()) => return Ok(()),
            Err(missed) if Instant::now() >= ends => return Err(JobError::Unready { name: name.to_owned(), within, source: missed }),
            Err(Missed::Answered { port: _, status: _ } | Missed::Unanswered { port: _, source: _ } | Missed::Command(_)) => {}
        }
    }
}

/// Every file of an environment's daemons its host's supervisor reads, with its bytes, and the status of each job its supervisor lists.
///
/// Each is under the prefix `zirbana.<backend>.<environment>.` (decisions 240 and 431), a job by its name and scope. Files are read from the
/// supervisor's folder and the engine's `daemons` folder of each scope. A supervisor is read where it runs: systemd's system manager where
/// `/run/systemd/system` exists, a user's manager where its socket under `/run/user/<uid>` does, and on a Mac the user's domain always and the
/// system's where a held file or one of `wanted` is of system scope, since only root lists it. A unit whose `NeedDaemonReload` is set, or that a
/// drop-in under its scope's folder changes, as `systemctl edit` writes, is left out of the files, so the plan reads its bytes as differing
/// (decision 235), as is each file of a wanted daemon whose uploaded binary differs from its source, read side by side as streams (decision 241),
/// a source that is absent failing before any step. On a machine `home` is its user's, and each file is read through `sudo -n`.
pub async fn observed<K>(
    on: On<'_>,
    os: Os,
    home: &Path,
    backend: &Name,
    environment: &Name,
    wanted: &[Daemon<K, Scope>],
) -> Result<(BTreeMap<PathBuf, Vec<u8>>, BTreeMap<(String, Scope), Status>), JobError> {
    let prefix = prefixed(backend, environment);
    let mut held = BTreeMap::new();
    for place in [Scope::User, Scope::System].into_iter().flat_map(|scope| [folder(os, scope, home), kept(scope, home, Own::Folder).join("daemons")]) {
        held.append(&mut named(on, &place, &prefix).await?);
    }
    let mut loaded = BTreeMap::new();
    for scope in [Scope::User, Scope::System] {
        let read = match (os, scope) {
            (Os::Macos, Scope::User) => true,
            (Os::Macos, Scope::System) => held.keys().any(|path| !path.starts_with(home)) || wanted.iter().any(|daemon| daemon.scope == Scope::System),
            (Os::Linux, Scope::User | Scope::System) => managed(on, scope).await?,
        };
        if !read {
            continue;
        }
        let listing = match os {
            Os::Macos => ran(on, command(on, scope == Scope::System, "launchctl").arg("list"), None).await?,
            Os::Linux => ran(on, systemctl(on, scope).args(["list-units", "--type=service", "--all", "--plain", "--no-legend", "--full", &format!("{prefix}*")]), None).await?,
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
            let (exit, output) = reading(on, os, scope, name).await?;
            if listed.contains(name) {
                loaded.insert((name.clone(), scope), status(os, name, exit, &output)?);
            }
            let drop_ins = output.lines().filter_map(|line| line.strip_prefix("DropInPaths=")).flat_map(str::split_whitespace);
            if output.lines().any(|line| line == "NeedDaemonReload=yes") || drop_ins.map(Path::new).any(|path| path.starts_with(&mine)) {
                held.remove(&mine.join(format!("{name}.service")));
            }
        }
    }
    for daemon in wanted {
        if let Some((copy, source)) = uploaded(&prefix, daemon, home)
            && !same(on, &source, &copy).await?
        {
            // A file carries the daemon its first dot-free word after the prefix names (decision 240).
            let carried = |path: &PathBuf| path.file_name().and_then(OsStr::to_str).and_then(|file| file.strip_prefix(&prefix)?.split_once('.')).map(|(word, _)| Name::try_new(word));
            held.retain(|path, _| !carried(path).is_some_and(|name| name.is_ok_and(|name| name == daemon.id.name)));
        }
    }
    Ok((held, loaded))
}

/// The status of a daemon's job, as `launchctl list <label>` (decision 233) or `systemctl show <unit>` (decision 421) prints it.
pub async fn observed_status(on: On<'_>, os: Os, scope: Scope, name: &str) -> Result<Status, JobError> {
    let (exit, output) = reading(on, os, scope, name).await?;
    Ok(status(os, name, exit, &output)?)
}

/// Whether a timer is loaded under a scope's supervisor, none where that supervisor does not run.
///
/// On a Mac it is where `launchctl list <label>` reads as any status but unloaded (decision 233), a calendar job that never ran printing its
/// `LastExitStatus` as 0, and a user's domain always runs. On Linux it is where `systemctl is-active` of its timer unit exits 0, as the
/// `enable --now` of its load leaves it (decision 489), 3 for an inactive unit and 4 for one no file holds being unloaded and any other exit a
/// failure (systemd's `src/systemctl/systemctl-is-active.c`), and none where the scope's manager runs no socket, as a container or a shell with
/// no user session holds (open row 195).
pub async fn timed(on: On<'_>, os: Os, scope: Scope, name: &str) -> Result<Option<bool>, JobError> {
    match os {
        Os::Macos => Ok(Some(observed_status(on, os, scope, name).await? != Status::Unloaded)),
        Os::Linux if !managed(on, scope).await? => Ok(None),
        Os::Linux => {
            let (command, output) = ran(on, systemctl(on, scope).args(["is-active", "--quiet", &format!("{name}.timer")]), None).await?;
            match output.status.code() {
                Some(0) => Ok(Some(true)),
                Some(3 | 4) => Ok(Some(false)),
                _ => Err(JobError::Failed { command, output }),
            }
        }
    }
}

/// Each unqualified program of a daemon whose binary is present, by the daemon's scope and its name, with its first file along `folders` that
/// the scope runs on the host.
///
/// `folders` is the supervisor's `PATH` (decision 232). A file runs under user scope where this user may execute it, as `access(2)` answers,
/// and under system scope where any execute bit is set, as root runs it. A folder this user may not search holds none, and a program no folder
/// holds is absent (decision 419). On a machine each program is searched by one command of the machine's shell, as its login user under user
/// scope and as root under system scope, whose `test -x` answers alike.
pub async fn found<K>(on: On<'_>, folders: &str, daemons: &[Daemon<K, Scope>]) -> Result<BTreeMap<(Scope, String), String>, JobError> {
    /// Each program found along `folders` on this computer, by its scope and name, as [`found`] rules it.
    async fn searched(bare: BTreeSet<(Scope, String)>, folders: String) -> Result<BTreeMap<(Scope, String), String>, JobError> {
        let searched = tokio::task::spawn_blocking(move || {
            let runs = |scope, file: &str| match (scope, fs_err::metadata(file)) {
                (Scope::User | Scope::System, Ok(held)) if !held.is_file() => Ok(false),
                (Scope::User, Ok(_)) => match rustix::fs::access(file, Access::EXEC_OK) {
                    Ok(()) => Ok(true),
                    Err(Errno::ACCESS) => Ok(false),
                    Err(error) => Err(io::Error::from(error)),
                },
                (Scope::System, Ok(held)) => Ok(held.mode() & 0o111 != 0),
                (Scope::User | Scope::System, Err(absent)) if matches!(absent.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied) => Ok(false),
                (Scope::User | Scope::System, Err(error)) => Err(error),
            };
            let mut found = BTreeMap::new();
            for (scope, program) in bare {
                let mut files = folders.split(':').map(|folder| format!("{folder}/{program}"));
                let file = files.find_map(|file| runs(scope, &file).map(|ran| ran.then_some(file)).transpose()).transpose()?;
                found.extend(file.map(|file| ((scope, program), file)));
            }
            Ok(found)
        });
        searched.await.map_err(io::Error::from).flatten().map_err(JobError::File)
    }
    let bare = daemons.iter().filter_map(|daemon| match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(program), Binary::Present) => Some((daemon.scope, program.clone())),
        (Program::Bare(_), Binary::File(_)) | (Program::Absolute(_), Binary::Present | Binary::File(_)) => None,
    });
    let bare = bare.collect::<BTreeSet<_>>();
    let On::Machine(_) = on else { return searched(bare, folders.to_owned()).await };
    // The script prints the first file it runs and exits 0, and exits 1 where no folder holds one.
    let script = r#"program=$1; shift; for folder do test -f "$folder/$program" && test -x "$folder/$program" && { printf %s "$folder/$program"; exit 0; }; done; exit 1"#;
    let mut found = BTreeMap::new();
    for (scope, program) in bare {
        let mut search = command(on, scope == Scope::System, "sh");
        search.args(["-c", script, "sh", &program]).args(folders.split(':'));
        match ran(on, &mut search, None).await? {
            (_, output) if output.status.code() == Some(1) => {}
            searched => drop(found.insert((scope, program), String::from_utf8_lossy(&succeeded(searched)?.stdout).into_owned())),
        }
    }
    Ok(found)
}

/// Carries out one change of a host's daemons in its scope's domain, then waits on a daemon it loaded or reloaded to pass the probe it carries
/// (decisions 225, 234, 239, 405, 430, and 431).
///
/// Each file is written by rename at mode 0600, a unit or a timer at 0644 since systemd reads no secret from either, beside the engine's `logs`
/// folder of its scope, and a load, a reload, or a write first copies its upload in place of its file (decision 241). On a Mac the change is
/// launchd's, and on Linux, this computer's or a machine's over its connection, systemd's.
pub async fn changed(on: On<'_>, os: Os, home: &Path, change: &Change) -> Result<(), JobError> {
    /// One change under launchd, in `gui/<uid>` where the user owns `/dev/console` and `user/<uid>` otherwise for user scope (decision 231), and
    /// `system` for system scope.
    ///
    /// A reload or a removal boots its job out first. A load or a reload writes its list and `bootstrap`s it, with `enable` before it alone where
    /// launchd's database of overrides holds the label as disabled, which would refuse it, so a label a person never disabled takes no entry there
    /// (section 08.2 row 01). A removal removes its files and its uploads once its job is out.
    async fn launchd(home: &Path, Change { name, scope, act, upload, ready: _ }: &Change) -> Result<(), JobError> {
        let root = *scope == Scope::System;
        let (files, removed) = match act {
            Act::Load(files) | Act::Reload(files) | Act::Write(files) => (Some(files), None),
            Act::Remove(removed) => (None, Some(removed)),
            Act::Unchanged => return Ok(()),
        };
        let domain = match scope {
            Scope::System => "system".to_owned(),
            Scope::User => {
                let uid = rustix::process::getuid().as_raw();
                let console = fs_err::tokio::metadata("/dev/console").await.map_err(JobError::File)?.uid();
                format!("{}/{uid}", if console == uid { "gui" } else { "user" })
            }
        };
        let target = format!("{domain}/{name}");
        let job = files.into_iter().flat_map(BTreeMap::keys).chain(removed.into_iter().flatten()).find(|path| path.extension().is_some_and(|extension| extension == "plist"));
        if let Act::Reload(_) | Act::Remove(_) = act {
            // launchd kills a job the `ExitTimeOut` of its list on disk after `bootout` asks it to stop, 10 seconds where no list states one,
            // as the engine writes a stop of no `within`, so `bootout` runs while it exits 0 or 36 for at most that and a second more, until it
            // exits 3 or 113.
            let seconds = match job {
                Some(file) => {
                    let (command, output) = ran(On::Here, command(On::Here, root, "plutil").args(["-extract", "ExitTimeOut", "raw", "-o", "-"]).arg(file), None).await?;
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
                let (command, output) = ran(On::Here, command(On::Here, root, "launchctl").args(["bootout", &target]), None).await?;
                match output.status.code() {
                    Some(3 | 113) => break,
                    Some(0 | 36) if Instant::now() < until => time::sleep(Duration::from_millis(100)).await,
                    _ => return Err(JobError::Failed { command, output }),
                }
            }
        }
        if let Some(files) = files {
            placed(On::Here, root, upload.as_ref()).await?;
            written(On::Here, root, &kept(*scope, home, Own::Folder).join("logs"), files).await?;
        }
        if let (Some(file), Act::Load(_) | Act::Reload(_)) = (job, act) {
            // A list in the supervisor's folder that a person disabled is enabled, since launchd refuses its `bootstrap`, and none other, since an
            // `enable` writes an entry no command removes.
            if file.starts_with(folder(Os::Macos, *scope, home))
                && disabled(&String::from_utf8_lossy(&succeeded(ran(On::Here, command(On::Here, root, "launchctl").args(["print-disabled", &domain]), None).await?)?.stdout), name)
            {
                succeeded(ran(On::Here, command(On::Here, root, "launchctl").args(["enable", &target]), None).await?)?;
            }
            succeeded(ran(On::Here, command(On::Here, root, "launchctl").args([OsStr::new("bootstrap"), OsStr::new(&domain), file.as_os_str()]), None).await?)?;
        }
        if let Some(removed) = removed {
            succeeded(ran(On::Here, command(On::Here, root, "rm").arg("-rf").args(removed).arg(kept(*scope, home, Own::Uploads { name })), None).await?)?;
        }
        Ok(())
    }

    /// One change under systemd, this computer's or a machine's over its connection.
    ///
    /// A daemon's unit takes `revert`, dropping any drop-in a person made, `daemon-reload`, and `reenable`, which links a unit with an `[Install]`
    /// section and unlinks one without, then `restart`, a reload resetting the count of its starts first. A timer, as `tend`'s, takes `daemon-reload`
    /// and `enable --now`, `restart` on a reload, and `disable --now` on a removal, never its service (decision 489). A removal stops its job,
    /// removes its files and its folder of uploads, reloads its manager, and resets a job it still lists as failed, so the manager collects it.
    /// With no manager of its scope running, a write and a removal change the files alone, since no manager holds a job to change (open row 195).
    async fn systemd(on: On<'_>, home: &Path, Change { name, scope, act, upload, ready: _ }: &Change) -> Result<(), JobError> {
        let root = *scope == Scope::System;
        // A change whose files hold a timer drives the timer, and never the service it starts (decision 489).
        let timers = |path: &PathBuf| path.extension().is_some_and(|extension| extension == "timer");
        let timer = match act {
            Act::Load(files) | Act::Reload(files) | Act::Write(files) => files.keys().any(timers),
            Act::Remove(files) => files.iter().any(timers),
            Act::Unchanged => return Ok(()),
        };
        let kind = if timer { "timer" } else { "service" };
        let unit = format!("{name}.{kind}");
        let running = match act {
            Act::Load(_) | Act::Reload(_) => true,
            Act::Write(_) | Act::Remove(_) | Act::Unchanged => managed(on, *scope).await?,
        };
        let steps: &[&[&str]] = match (act, timer) {
            (Act::Write(_) | Act::Remove(_), _) if !running => &[],
            (Act::Load(_), false) => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit], &["restart", &unit]],
            (Act::Reload(_), false) => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit], &["reset-failed", &unit], &["restart", &unit]],
            (Act::Write(_), false) => &[&["revert", &unit], &["daemon-reload"], &["reenable", &unit]],
            (Act::Remove(_), false) => &[&["stop", &unit]],
            (Act::Load(_), true) => &[&["daemon-reload"], &["enable", "--now", &unit]],
            (Act::Reload(_), true) => &[&["daemon-reload"], &["restart", &unit]],
            (Act::Write(_), true) | (Act::Unchanged, _) => &[],
            (Act::Remove(_), true) => &[&["disable", "--now", &unit]],
        };
        if let Act::Load(files) | Act::Reload(files) | Act::Write(files) = act {
            placed(on, root, upload.as_ref()).await?;
            written(on, root, &kept(*scope, home, Own::Folder).join("logs"), files).await?;
        }
        for arguments in steps {
            let (command, output) = ran(on, systemctl(on, *scope).args(*arguments), None).await?;
            // A unit no manager holds has nothing to stop.
            if !(output.status.success() || matches!((*arguments, output.status.code()), (["stop", _], Some(5)))) {
                return Err(JobError::Failed { command, output });
            }
        }
        let Act::Remove(files) = act else { return Ok(()) };
        succeeded(ran(on, command(on, root, "rm").arg("-rf").args(files).arg(kept(*scope, home, Own::Uploads { name })), None).await?)?;
        if !running {
            return Ok(());
        }
        succeeded(ran(on, systemctl(on, *scope).arg("daemon-reload"), None).await?)?;
        let listed = succeeded(ran(on, systemctl(on, *scope).args(["list-units", &format!("--type={kind}"), "--all", "--plain", "--no-legend", "--full", &unit]), None).await?)?;
        if listed.stdout.split(u8::is_ascii_whitespace).any(|word| word == unit.as_bytes()) {
            succeeded(ran(on, systemctl(on, *scope).args(["reset-failed", &unit]), None).await?)?;
        }
        Ok(())
    }
    match os {
        Os::Macos => launchd(home, change).await?,
        Os::Linux => systemd(on, home, change).await?,
    }
    match &change.ready {
        Some(ready) => answered(on, os, change.scope, &change.name, ready).await,
        None => Ok(()),
    }
}

/// Copies a file from its source on this computer to its place on a host at mode 0755 by rename, streamed, a daemon's uploaded binary or the
/// engine's own copy.
///
/// A job running the file before runs it until its reload (decision 241). Here it is written as the engine itself under user scope, and as root
/// through `sudo -n sh` and `cp`, and on a machine over its connection, written as root or as the machine's user by scope.
pub async fn placed(on: On<'_>, root: bool, upload: Option<&(PathBuf, PathBuf)>) -> Result<(), JobError> {
    let Some((copy, source)) = upload else { return Ok(()) };
    match (on, root) {
        (On::Machine(machine), _) => {
            let file = fs_err::tokio::File::open(source).await.map_err(JobError::File)?;
            ssh::written(machine, &text(copy)?, 0o755, root, file).await?;
            Ok(())
        }
        (On::Here, true) => {
            let script = r#"mkdir -p "${2%/*}" && staged=$(mktemp "${2%/*}/.tmpXXXXXX") && cp "$1" "$staged" && chmod 0755 "$staged" && mv -f "$staged" "$2""#;
            succeeded(ran(on, command(on, root, "sh").args([OsStr::new("-c"), OsStr::new(script), OsStr::new("sh"), source.as_os_str(), copy.as_os_str()]), None).await?).map(drop)
        }
        // The bytes go to a file beside the copy at mode 0755, then by rename in place of any there, so a timer that runs the copy while it
        // is written runs the one before or the one after.
        (On::Here, false) => {
            let (source, copy) = (source.clone(), copy.clone());
            let written = tokio::task::spawn_blocking(move || {
                let place = copy.parent().unwrap_or_else(|| Path::new("."));
                fs_err::create_dir_all(place)?;
                let mut staged = NamedTempFile::new_in(place)?;
                io::copy(&mut fs_err::File::open(&source)?, &mut staged)?;
                staged.as_file().set_permissions(Permissions::from_mode(0o755))?;
                staged.persist(&copy).map(drop).map_err(io::Error::from)
            });
            written.await.map_err(io::Error::from).flatten().map_err(JobError::File)
        }
    }
}

/// Whether the file at `copy` on a host holds the bytes of the file at `source` on this computer, none where no copy is, an absent source
/// failing.
///
/// Each is compared by its SHA-256, streamed here, and on a machine by `sha256sum` reading the copy as root (decisions 241 and 488).
pub async fn same(on: On<'_>, source: &Path, copy: &Path) -> Result<bool, JobError> {
    // The SHA-256 of a file of this computer in lowercase hex, none where `absent` holds and no file is there.
    let hashed = async |path: &Path, absent: bool| {
        let path = path.to_owned();
        let read = tokio::task::spawn_blocking(move || {
            let mut file = match fs_err::File::open(&path) {
                Err(gone) if absent && gone.kind() == io::ErrorKind::NotFound => return Ok(None),
                file => file?,
            };
            let (mut digest, mut chunk) = (Hash::new(), vec![0; 1 << 16]);
            loop {
                match io::Read::read(&mut file, &mut chunk)? {
                    0 => return Ok(Some(hex::encode(digest.finalize()))),
                    read => digest.update(chunk.get(..read).unwrap_or_default()),
                }
            }
        });
        read.await.map_err(io::Error::from).flatten().map_err(JobError::File)
    };
    let wanted = hashed(source, false).await?;
    let held = match on {
        On::Here => hashed(copy, true).await?,
        On::Machine(_) => match ran(on, command(on, true, "sha256sum").arg(copy), None).await? {
            (_, output) if output.status.success() => output.stdout.split(u8::is_ascii_whitespace).next().map(|digest| String::from_utf8_lossy(digest).into_owned()),
            (_, _) => None,
        },
    };
    Ok(held.is_some() && held == wanted)
}

/// The bytes of each of these files of a host that exists, by its path, read as root on a machine.
pub async fn contents(on: On<'_>, paths: impl IntoIterator<Item = &Path>) -> Result<BTreeMap<PathBuf, Vec<u8>>, JobError> {
    let mut held = BTreeMap::new();
    for path in paths {
        let bytes = match on {
            On::Here => match fs_err::tokio::read(path).await {
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => None,
                bytes => Some(bytes.map_err(JobError::File)?),
            },
            // `cat` of a file absent exits 1, as any failure to read one does, so absence exits 3 before it.
            On::Machine(_) =>
                match ran(on, command(on, true, "sh").args([OsStr::new("-c"), OsStr::new(r#"test -e "$1" || exit 3; exec cat "$1""#), OsStr::new("sh"), path.as_os_str()]), None).await? {
                    (_, output) if output.status.code() == Some(3) => None,
                    read => Some(succeeded(read)?.stdout),
                },
        };
        held.extend(bytes.map(|bytes| (path.to_owned(), bytes)));
    }
    Ok(held)
}

/// Each file directly under `place` on a host whose name opens with `prefix`, with its bytes, none where `place` does not exist: a file of mode
/// 0600 under a root's folder read as root here, and every file read as root on a machine.
async fn named(on: On<'_>, place: &Path, prefix: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, JobError> {
    let paths = match on {
        On::Here => {
            let mut entries = match fs_err::tokio::read_dir(place).await {
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
                entries => entries.map_err(JobError::File)?,
            };
            let mut paths = Vec::new();
            while let Some(entry) = entries.next_entry().await.map_err(JobError::File)? {
                if entry.file_type().await.map_err(JobError::File)?.is_file() && entry.file_name().to_str().is_some_and(|name| name.starts_with(prefix)) {
                    paths.push(entry.path());
                }
            }
            paths
        }
        On::Machine(_) => {
            let script = r#"test ! -d "$1" || exec find "$1" -mindepth 1 -maxdepth 1 -type f -name "$2*" -print0"#;
            let found = ran(on, command(on, true, "sh").args([OsStr::new("-c"), OsStr::new(script), OsStr::new("sh"), place.as_os_str(), OsStr::new(prefix)]), None).await?;
            succeeded(found)?.stdout.split(|byte| *byte == 0).filter(|path| !path.is_empty()).map(|path| PathBuf::from(OsStr::from_bytes(path))).collect()
        }
    };
    let mut held = BTreeMap::new();
    for path in paths {
        let read = match on {
            On::Here => fs_err::tokio::read(&path).await,
            On::Machine(_) => Err(io::ErrorKind::PermissionDenied.into()),
        };
        let bytes = match read {
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => succeeded(ran(on, command(on, true, "cat").arg(&path), None).await?)?.stdout,
            bytes => bytes.map_err(JobError::File)?,
        };
        held.insert(path, bytes);
    }
    Ok(held)
}

/// Writes each file by rename at its mode, the bytes going to a file of a name of its own beside its path then in place of it, with the engine's
/// `logs` folder a supervisor opens a daemon's output in: a unit and a timer at 0644 and every other file at 0600. Under user scope the engine
/// writes them itself, and as root through `sudo -n sh`, the staged file's name opening with a dot, so no listing of the folder reads it. On a
/// machine each is written over its connection as root or as the machine's user by scope, the folders it makes owned alike.
async fn written(on: On<'_>, root: bool, logs: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<(), JobError> {
    let mode = |path: &Path| if path.extension().is_some_and(|extension| extension == "service" || extension == "timer") { 0o644 } else { 0o600 };
    match (on, root) {
        (On::Machine(machine), _) => {
            succeeded(ran(on, command(on, root, "install").arg("-d").arg(logs), None).await?)?;
            for (path, bytes) in files {
                ssh::written(machine, &text(path)?, mode(path), root, bytes.as_slice()).await?;
            }
            Ok(())
        }
        (On::Here, true) => {
            let script = r#"mkdir -p "${1%/*}" "$3" && umask 077 && staged=$(mktemp "${1%/*}/.tmpXXXXXX") && cat > "$staged" && chmod "$2" "$staged" && mv -f "$staged" "$1""#;
            for (path, bytes) in files {
                let octal = format!("{:o}", mode(path));
                let arguments = [OsStr::new("-c"), OsStr::new(script), OsStr::new("sh"), path.as_os_str(), OsStr::new(&octal), logs.as_os_str()];
                succeeded(ran(on, command(on, root, "sh").args(arguments), Some(bytes)).await?)?;
            }
            Ok(())
        }
        (On::Here, false) => {
            let (logs, files) = (logs.to_owned(), files.clone());
            let staged = tokio::task::spawn_blocking(move || {
                fs_err::create_dir_all(&logs)?;
                files.into_iter().try_for_each(|(path, bytes)| {
                    let place = path.parent().unwrap_or_else(|| Path::new("/"));
                    fs_err::create_dir_all(place)?;
                    let mut staged = NamedTempFile::new_in(place)?;
                    staged.write_all(&bytes)?;
                    staged.as_file().set_permissions(Permissions::from_mode(mode(&path)))?;
                    staged.persist(&path).map(drop).map_err(io::Error::from)
                })
            });
            staged.await.map_err(io::Error::from).flatten().map_err(JobError::File)
        }
    }
}

/// Whether the manager of a scope runs, where systemd's own socket of it exists: `/run/systemd/system` for the system's, and `systemd/private` of
/// `/run/user/<uid>` for a user's (`sd_booted(3)`), the machine's user's id on a machine.
async fn managed(on: On<'_>, scope: Scope) -> Result<bool, JobError> {
    let socket = match (on, scope) {
        (On::Here | On::Machine(_), Scope::System) => "/run/systemd/system".to_owned(),
        (On::Here, Scope::User) => runtime().join("systemd/private").display().to_string(),
        (On::Machine(_), Scope::User) => r#""/run/user/$(id -u)/systemd/private""#.to_owned(),
    };
    match on {
        On::Here => fs_err::tokio::try_exists(socket).await.map_err(JobError::File),
        On::Machine(_) => Ok(ran(on, command(on, false, "sh").args(["-c", &format!("test -e {socket}")]), None).await?.1.status.success()),
    }
}

/// What a job's supervisor prints of its status, with its exit, an exit by a signal read as -1, which no reading takes as its own: `launchctl
/// list <label>`, or `systemctl show` of the properties of decision 421 beside `NeedDaemonReload` and `DropInPaths`.
async fn reading(on: On<'_>, os: Os, scope: Scope, name: &str) -> Result<(i32, String), JobError> {
    let (_, output) = match os {
        Os::Macos => ran(on, command(on, scope == Scope::System, "launchctl").args(["list", name]), None).await?,
        Os::Linux => {
            let properties = ["MainPID", "ExecMainCode", "ExecMainStatus", "NeedDaemonReload", "DropInPaths"].map(|property| format!("--property={property}"));
            ran(on, systemctl(on, scope).arg("show").args(properties).arg(format!("{name}.service")), None).await?
        }
    };
    Ok((output.status.code().unwrap_or(-1), String::from_utf8_lossy(&output.stdout).into_owned()))
}

/// The folder of the user's own manager and bus, `/run/user/<uid>`.
fn runtime() -> PathBuf { PathBuf::from(format!("/run/user/{}", rustix::process::getuid().as_raw())) }

/// A program run as root through `sudo` where `root` holds, `sudo -n` on a machine and here with no terminal, and as the caller otherwise.
fn command(on: On<'_>, root: bool, program: &str) -> Command {
    let mut command = Command::new(if root { "sudo" } else { program });
    if root {
        // With no terminal no one answers a password prompt (decision 418).
        if matches!(on, On::Machine(_)) || !io::stdin().is_terminal() {
            command.arg("-n");
        }
        command.arg(program);
    }
    command
}

/// `systemctl` of a scope's manager: as root under system scope, and with `--user` and the user's runtime folder under user scope, which a
/// machine's login sets itself.
fn systemctl(on: On<'_>, scope: Scope) -> Command {
    let mut command = command(on, scope == Scope::System, "systemctl");
    if scope == Scope::User {
        command.arg("--user").env("XDG_RUNTIME_DIR", runtime());
    }
    command
}

/// Runs a command with `input` on its standard input, and returns its text, `sudo -n` included, beside what it ended with.
///
/// On a machine its words are quoted for the user's shell and run on an exec channel, with no variable of the command's own, since a login
/// there sets the session's (`pam_systemd(8)`), and its exit is the status the channel reports.
async fn ran(on: On<'_>, command: &mut Command, input: Option<&[u8]>) -> Result<(String, Output), JobError> {
    let std = command.as_std();
    let words = || core::iter::once(std.get_program()).chain(std.get_args());
    let text = spoken(command);
    let spawn = |source| JobError::Run { command: text.clone(), source };
    let On::Machine(machine) = on else {
        command.stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = command.spawn().map_err(spawn)?;
        if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(bytes).await.map_err(spawn)?;
        }
        let output = child.wait_with_output().await.map_err(spawn)?;
        return Ok((text, output));
    };
    let unicode = words().map(|word| word.to_str().ok_or_else(|| spawn(io::Error::new(io::ErrorKind::InvalidInput, "a word sent to a machine is no UTF-8")))).collect::<Result<Vec<_>, _>>()?;
    let line = shlex::try_join(unicode).map_err(MachineError::from)?;
    let Ran { out, err, status } = ssh::ran(machine, &line, input.unwrap_or_default()).await?;
    // A channel's exit status is a process's exit code, at most 255, and a wait status holds it in its second byte.
    let [code, ..] = status.min(u32::from(u8::MAX)).to_le_bytes();
    Ok((text, Output { status: ExitStatus::from_raw(i32::from(code) << 8), stdout: out, stderr: err }))
}

/// A command's words as one line of text a person reads, `sudo -n` included.
fn spoken(command: &Command) -> String { command.as_std().get_args().fold(command.as_std().get_program().display().to_string(), |line, word| format!("{line} {}", word.display())) }

/// The path of a file a machine writes, which a word sent to it holds as text.
fn text(path: &Path) -> Result<String, JobError> {
    path.to_str().map(str::to_owned).ok_or_else(|| JobError::File(io::Error::new(io::ErrorKind::InvalidInput, "a path of a machine's file is no UTF-8")))
}

/// The output of a program that exited 0, or its failure naming its command.
fn succeeded((command, output): (String, Output)) -> Result<Output, JobError> { if output.status.success() { Ok(output) } else { Err(JobError::Failed { command, output }) } }
