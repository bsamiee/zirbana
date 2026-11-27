use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{Metadata, Permissions};
use std::io::{self, IsTerminal as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};

use futures::{StreamExt as _, future, stream};
use gix::config::tree::Core;
use hmac_sha256::Hash;
use http::header::HOST;
use http::{Request, StatusCode};
use nonempty_collections::NEVec;
use rustix::fs::Access;
use rustix::io::Errno;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::task;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_util::either::Either;
use zirbana_document::{Binary, Daemon, Program};
use zirbana_planner::folder::{Own, Subfolder, kept};
use zirbana_planner::supervisor::{Change, OWN, Status, folder, path, prefixed, uploaded};
use zirbana_planner::tend::{Entry, Held, ROTATED, Trim};
use zirbana_store::written;
use zirbana_types::{ExecProbe, Http, HttpPath, HttpProbe, Name, Os, Ready, Refusal, Scope, TcpProbe};

use crate::ssh::{self, Machine, Ran};
use crate::{Call, DriverError, fetch};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum On<'machine> {
    Here(Os),
    Machine(&'machine Machine),
}

#[derive(Debug)]
pub struct Observed {
    pub held: BTreeMap<PathBuf, Vec<u8>>,
    pub loaded: BTreeMap<(String, Scope), Status>,
    pub nofile: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn answered(on: On<'_>, scope: Scope, name: &str, ready: &Ready) -> Result<(), DriverError> {
    const TRY: Duration = Duration::from_secs(1);
    async fn reached(on: On<'_>, port: NonZero<u16>, path: Option<&HttpPath>, within: Duration) -> Result<(), DriverError> {
        let call = || Call::Probe { port };
        let [v4, v6] = [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)].map(|address| SocketAddr::new(address, port.get()));
        let tried = async {
            let (stream, at) = match on {
                On::Here(_) => {
                    let stream = TcpStream::connect(&[v4, v6][..]).await.map_err(|source| DriverError::Connect { call: call(), source })?;
                    let at = stream.peer_addr().map_err(|source| DriverError::Connect { call: call(), source })?;
                    (Either::Left(stream), at)
                }
                On::Machine(machine) => {
                    let opened = match ssh::direct(machine, v4).await {
                        Err(russh::Error::ChannelOpenFailure(_)) => ssh::direct(machine, v6).await.map(|stream| (stream, v6)),
                        opened => opened.map(|stream| (stream, v4)),
                    };
                    let (stream, at) = opened.map_err(|source| DriverError::Channel { call: call(), source: Box::new(source) })?;
                    (Either::Right(stream), at)
                }
            };
            let Some(path) = path else { return Ok::<_, DriverError>(()) };
            let request = Request::get(path.as_ref()).header(HOST, at.to_string()).body(String::new()).map_err(|source| DriverError::Request { call: call(), source })?;
            let answer = fetch::exchanged(stream, &call(), request).await?;
            (answer.status() < StatusCode::BAD_REQUEST).ok_or_else(|| DriverError::Answered { call: call(), status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() })
        };
        time::timeout(within, tried).await.map_err(|Elapsed { .. }| DriverError::Stalled { call: call(), within }).flatten()
    }
    let within = match ready {
        Ready::Tcp(TcpProbe { tcp: _, within }) | Ready::Http(HttpProbe { http: _, within }) | Ready::Exec(ExecProbe { exec: _, within }) => Duration::from(*within),
        Ready::Notify => return Ok(()),
    };
    let ends = Instant::now() + within;
    let mut ticks = time::interval(TRY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let left = ends.saturating_duration_since(Instant::now()).max(TRY);
        let tried = match ready {
            Ready::Tcp(TcpProbe { tcp, within: _ }) => reached(on, *tcp, None, left).await,
            Ready::Http(HttpProbe { http: Http { port: Some(port), path }, within: _ }) => reached(on, *port, Some(path), left).await,
            Ready::Exec(ExecProbe { exec, within: _ }) => {
                let mut probe = command(on, scope, "env");
                probe.arg(format!("PATH={}", path(os(on)))).args(exec.iter());
                let std = probe.as_std();
                let stalled = DriverError::Stalled { call: Call::Command { command: ssh::spoken(iter::chain([std.get_program()], std.get_args())).display().to_string() }, within: left };
                time::timeout(left, ran(on, &mut probe, &[])).await.map_err(|Elapsed { .. }| stalled).flatten().and_then(succeeded).map(drop)
            }
            Ready::Http(HttpProbe { http: Http { port: None, path: _ }, within: _ }) | Ready::Notify => Ok(()),
        };
        let Err(last) = tried else { return Ok(()) };
        if Instant::now() >= ends {
            return Err(DriverError::Missed { name: name.to_owned(), within, source: Box::new(last) });
        }
    }
}

pub async fn observed<K>(on: On<'_>, home: &Path, backend: &Name, environment: &Name, wanted: &[Daemon<K, Scope>]) -> Result<Observed, DriverError> {
    let prefix = prefixed(backend, environment);
    let mut filed = BTreeMap::new();
    for place in [Scope::User, Scope::System].into_iter().flat_map(|scope| [folder(os(on), scope, home), kept(scope, home, Own::In(Subfolder::Daemons))]) {
        filed.append(&mut named(on, &place, &prefix).await?);
    }
    let Observed { mut held, loaded, nofile } = match on {
        On::Here(Os::Macos) => launchd::observed(&prefix, filed).await?,
        On::Here(Os::Linux) | On::Machine(_) => systemd::observed(on, home, &prefix, filed).await?,
    };
    let mut stale = BTreeSet::new();
    for daemon in wanted {
        if let Some((copy, source)) = uploaded(&prefix, daemon, home)
            && !same(on, &source, &copy).await?
        {
            stale.insert(&daemon.id.name);
        }
    }
    let owner = |path: &Path| path.file_name()?.to_str()?.strip_prefix(&prefix)?.split_once('.').map(|(word, _)| Name::try_new(word));
    held.retain(|path, _| match owner(path) {
        Some(Ok(name)) => !stale.contains(&name),
        Some(Err(
            Refusal::Value { rule: _, found: _ }
            | Refusal::Duplicate { subject: _, by: _ }
            | Refusal::Unresolved { subject: _, names: _, within: _ }
            | Refusal::Unhonored { subject: _, field: _, by: _ }
            | Refusal::Cycle { daemon: _ },
        ))
        | None => true,
    });
    Ok(Observed { held, loaded, nofile })
}

pub async fn observed_status(on: On<'_>, scope: Scope, name: &str) -> Result<Status, DriverError> {
    match on {
        On::Here(Os::Macos) => launchd::status(scope, name).await,
        On::Here(Os::Linux) | On::Machine(_) => systemd::status(on, scope, name).await,
    }
}

pub async fn timed(on: On<'_>, scope: Scope, name: &str) -> Result<Option<bool>, DriverError> {
    match on {
        On::Here(Os::Macos) => match launchd::status(scope, name).await? {
            Status::Unloaded => Ok(Some(false)),
            Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => Ok(Some(true)),
        },
        On::Here(Os::Linux) | On::Machine(_) => systemd::timed(on, scope, name).await,
    }
}

pub async fn found<K>(on: On<'_>, folders: &str, daemons: &[Daemon<K, Scope>]) -> Result<BTreeMap<(Scope, String), String>, DriverError> {
    const SEARCH: &str = r#"program=$1; shift; for folder do test -f "$folder/$program" && test -x "$folder/$program" && { printf %s "$folder/$program"; exit 0; }; done; exit 3"#;
    let bare = daemons.iter().filter_map(|daemon| match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(program), Binary::Present) => Some((daemon.scope, program.clone())),
        (Program::Bare(_), Binary::File(_)) | (Program::Absolute(_), Binary::Present | Binary::File(_)) => None,
    });
    let bare = bare.collect::<BTreeSet<_>>();
    let On::Machine(_) = on else {
        let folders = folders.to_owned();
        let searched = task::spawn_blocking(move || {
            let runs = |scope: Scope, file: &str| match (scope, fs_err::metadata(file), rustix::fs::access(file, Access::EXEC_OK)) {
                (Scope::User | Scope::System, Ok(held), _) if !held.is_file() => Ok(false),
                (Scope::User, Ok(_), Ok(())) => Ok(true),
                (Scope::User, Ok(_), Err(Errno::ACCESS)) => Ok(false),
                (Scope::User, Ok(_), Err(refused)) => Err(io::Error::from(refused)),
                (Scope::System, Ok(held), _) => Ok(held.mode() & 0o111 != 0),
                (Scope::User | Scope::System, Err(absent), _) if matches!(absent.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied) => Ok(false),
                (Scope::User | Scope::System, Err(failed), _) => Err(failed),
            };
            let first =
                |scope: Scope, program: &str| folders.split(':').map(|folder| format!("{folder}/{program}")).find_map(|file| runs(scope, &file).map(|runnable| runnable.then_some(file)).transpose());
            bare.into_iter().filter_map(|(scope, program)| first(scope, &program).map(|located| located.map(|path| ((scope, program), path)))).collect::<io::Result<BTreeMap<_, _>>>()
        });
        return Ok(searched.await.map_err(io::Error::from)??);
    };
    let mut found = BTreeMap::new();
    for (scope, program) in bare {
        let (command, output) = ran(on, command(on, scope, "sh").args(["-c", SEARCH, "sh", &program]).args(folders.split(':')), &[]).await?;
        if output.status.code() != Some(3) {
            found.insert((scope, program), String::from_utf8_lossy(&succeeded((command, output))?.stdout).into_owned());
        }
    }
    Ok(found)
}

pub async fn changed(on: On<'_>, home: &Path, change: &Change) -> Result<(), DriverError> {
    match on {
        On::Here(Os::Macos) => launchd::changed(home, change).await?,
        On::Here(Os::Linux) | On::Machine(_) => systemd::changed(on, home, change).await?,
    }
    match &change.ready {
        Some(ready) => answered(on, change.scope, &change.name, ready).await,
        None => Ok(()),
    }
}

pub async fn placed(on: On<'_>, scope: Scope, (copy, source): &(PathBuf, PathBuf)) -> Result<(), DriverError> {
    let bytes = fs_err::tokio::read(source).await?;
    wrote(on, scope, copy, Permissions::from_mode(0o755), bytes).await
}

pub async fn same(on: On<'_>, source: &Path, copy: &Path) -> Result<bool, DriverError> {
    const HELD: &str = r#"test -e "$1" || exit 3; held=$(sha256sum < "$1") || exit; test "${held%% *}" = "$2" || exit 3"#;
    let hashed = async |path: &Path| {
        let path = path.to_owned();
        let read = task::spawn_blocking(move || match fs_err::read(&path) {
            Ok(bytes) => Ok(Some(Hash::hash(&bytes))),
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(failed) => Err(failed),
        });
        Ok::<_, DriverError>(read.await.map_err(io::Error::from)??)
    };
    let Some(wanted) = hashed(source).await? else { return Ok(false) };
    match on {
        On::Here(_) => Ok(hashed(copy).await? == Some(wanted)),
        On::Machine(_) => {
            let digest = hex::encode(wanted);
            let arguments = [OsStr::new("-c"), OsStr::new(HELD), OsStr::new("sh"), copy.as_os_str(), OsStr::new(&digest)];
            let (command, output) = ran(on, command(on, Scope::System, "sh").args(arguments), &[]).await?;
            match output.status.code() {
                Some(3) => Ok(false),
                Some(_) | None => succeeded((command, output)).map(|_: Output| true),
            }
        }
    }
}

pub async fn contents(on: On<'_>, paths: impl IntoIterator<Item = &Path>) -> Result<BTreeMap<PathBuf, Vec<u8>>, DriverError> {
    async fn catted(on: On<'_>, path: &Path) -> Result<Option<Vec<u8>>, DriverError> {
        const CAT: &str = r#"test -e "$1" || exit 3; exec cat "$1""#;
        let (command, output) = ran(on, command(on, Scope::System, "sh").args([OsStr::new("-c"), OsStr::new(CAT), OsStr::new("sh"), path.as_os_str()]), &[]).await?;
        if output.status.code() == Some(3) {
            return Ok(None);
        }
        Ok(Some(succeeded((command, output))?.stdout))
    }
    let mut held = BTreeMap::new();
    for path in paths {
        let read = match on {
            On::Here(_) => match fs_err::tokio::read(path).await {
                Ok(bytes) => Some(Some(bytes)),
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => Some(None),
                Err(denied) if denied.kind() == io::ErrorKind::PermissionDenied => None,
                Err(failed) => return Err(failed.into()),
            },
            On::Machine(_) => None,
        };
        let answer = match read {
            Some(local) => local,
            None => catted(on, path).await?,
        };
        held.extend(answer.map(|bytes| (path.to_owned(), bytes)));
    }
    Ok(held)
}

pub async fn held(os: Os, scope: Scope, home: &Path) -> Result<Held, DriverError> {
    let standing = |exists: bool| if exists { Entry::Standing } else { Entry::Gone };
    let walked = move |config: PathBuf, metadata: Metadata| -> Result<Entry, DriverError> {
        let staging = move || Ok(Entry::Staging { modified: metadata.modified()? });
        if !fs_err::exists(&config)? {
            return staging();
        }
        let file = gix::config::File::from_path_no_includes(config, gix::config::Source::Local)?;
        let Some(worktree) = file.string(&Core::WORKTREE) else { return staging() };
        Ok(standing(fs_err::exists(gix::path::from_bstring(worktree)?)?))
    };
    let rooted = move |entry: PathBuf, metadata: Metadata| -> Result<Entry, DriverError> {
        if entry.file_name().is_some_and(|name| name.as_bytes().starts_with(b".")) {
            return Ok(Entry::Staging { modified: metadata.modified()? });
        }
        Ok(standing(fs_err::exists(OsStr::from_bytes(&fs_err::read(entry)?))?))
    };
    let listed = async |subfolder: Subfolder, kind: fn(&Metadata) -> bool| {
        let found = entries(&kept(scope, home, Own::In(subfolder))).await?.into_iter().filter(move |(_, metadata)| kind(metadata));
        Ok::<_, DriverError>(found.filter_map(|(path, metadata)| Some((path.file_name()?.to_str()?.to_owned(), path, metadata))).collect::<Vec<_>>())
    };
    let (repositories, recorded) = (listed(Subfolder::Snapshots, Metadata::is_dir).await?, listed(Subfolder::Roots, Metadata::is_file).await?);
    let read = task::spawn_blocking(move || {
        let snapshots = repositories.into_iter().map(|(key, path, metadata)| Ok((key, walked(path.join("config"), metadata)?))).collect::<Result<BTreeMap<_, _>, DriverError>>()?;
        let roots = recorded.into_iter().map(|(key, path, metadata)| Ok((key, rooted(path, metadata)?))).collect::<Result<BTreeMap<_, _>, DriverError>>()?;
        Ok::<_, DriverError>((snapshots, roots))
    });
    let (snapshots, roots) = read.await.map_err(io::Error::from)??;
    let copies = entries(&kept(scope, home, Own::In(Subfolder::Engine)))
        .await?
        .into_iter()
        .filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
    let copies = copies.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), kept(scope, home, Own::Engine { version })))).collect();
    let mut jobs = named(On::Here(os), &folder(os, scope, home), OWN).await?;
    jobs.append(&mut named(On::Here(os), &kept(scope, home, Own::In(Subfolder::Daemons)), OWN).await?);
    let logs = listed(Subfolder::Logs, Metadata::is_file).await?.into_iter().map(|(file, _, metadata)| (file, metadata.len())).collect();
    Ok(Held { copies, jobs, logs, snapshots, roots })
}

pub async fn tidied(scope: Scope, home: &Path, trim: Trim, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let gone = |removal: io::Result<()>| match removal {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok::<_, DriverError>(removal?),
    };
    let Trim { copies, rotated, removed, snapshots, roots } = trim;
    let engines = copies.iter().map(|version| kept(scope, home, Own::In(Subfolder::Engine)).join(version));
    let folders = iter::chain(engines, snapshots.iter().map(|key| kept(scope, home, Own::Snapshot { key })));
    let folders = stream::iter(folders).map(async |folder| gone(fs_err::tokio::remove_dir_all(folder).await));
    let within = |subfolder: Subfolder| move |file: String| kept(scope, home, Own::In(subfolder)).join(file);
    let files = iter::chain(removed.into_iter().map(within(Subfolder::Logs)), roots.into_iter().map(within(Subfolder::Roots)));
    let files = stream::iter(files).map(async |file| gone(fs_err::tokio::remove_file(file).await));
    let rotations = stream::iter(rotated).map(async |name| {
        let log = kept(scope, home, Own::Log { name: &name });
        for number in (1..ROTATED).rev() {
            gone(fs_err::tokio::rename(log.with_added_extension(number.to_string()), log.with_added_extension((number + 1).to_string())).await)?;
        }
        let truncated = task::spawn_blocking(move || {
            let mut live = fs_err::OpenOptions::new().read(true).write(true).open(&log)?;
            let mode = live.metadata()?.permissions();
            written(&log.with_added_extension("1"), mode, &mut live)?;
            live.set_len(0)
        });
        Ok::<_, DriverError>(truncated.await.map_err(io::Error::from)??)
    });
    let bounded = bound.get();
    let tidying = stream::select(folders.buffer_unordered(bounded), stream::select(files.buffer_unordered(bounded), rotations.buffer_unordered(bounded)));
    let failed = tidying.filter_map(async |tidied| tidied.err()).collect().await;
    NEVec::try_from_vec(failed).map_or(Ok(()), Err)
}

const fn os(on: On<'_>) -> Os {
    match on {
        On::Here(os) => os,
        On::Machine(_) => Os::Linux,
    }
}

async fn named(on: On<'_>, place: &Path, prefix: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, DriverError> {
    const FIND: &str = r#"test ! -d "$1" || exec find "$1" -mindepth 1 -maxdepth 1 -type f -name "$2*" -print0"#;
    let paths = match on {
        On::Here(_) => {
            let filed = entries(place).await?.into_iter().filter(|(path, metadata)| metadata.is_file() && path.file_name().is_some_and(|file| file.as_bytes().starts_with(prefix.as_bytes())));
            filed.map(|(path, _)| path).collect::<Vec<_>>()
        }
        On::Machine(_) => {
            let arguments = [OsStr::new("-c"), OsStr::new(FIND), OsStr::new("sh"), place.as_os_str(), OsStr::new(prefix)];
            let listed = succeeded(ran(on, command(on, Scope::System, "sh").args(arguments), &[]).await?)?;
            listed.stdout.split(|byte| *byte == 0).filter(|path| !path.is_empty()).map(|path| PathBuf::from(OsStr::from_bytes(path))).collect()
        }
    };
    contents(on, paths.iter().map(PathBuf::as_path)).await
}

async fn entries(place: &Path) -> Result<Vec<(PathBuf, Metadata)>, DriverError> {
    let place = place.to_owned();
    let listed = task::spawn_blocking(move || match fs_err::read_dir(&place) {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        listing => listing?.map(|read| read.and_then(|entry| Ok((entry.path(), entry.metadata()?)))).collect::<io::Result<Vec<_>>>(),
    });
    Ok(listed.await.map_err(io::Error::from)??)
}

async fn laid(on: On<'_>, home: &Path, change: &Change, files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<(), DriverError> {
    let Change { name, scope, act: _, upload, ready: _ } = change;
    let (service, timer) = (OsStr::new("service"), OsStr::new("timer"));
    removed(on, *scope, [kept(*scope, home, Own::Uploads { name })]).await?;
    if let Some(upload) = upload {
        placed(on, *scope, upload).await?;
    }
    succeeded(ran(on, command(on, *scope, "mkdir").arg("-p").arg(kept(*scope, home, Own::In(Subfolder::Logs))), &[]).await?)?;
    for (path, bytes) in files {
        let mode = if path.extension().is_some_and(|extension| extension == service || extension == timer) { 0o644 } else { 0o600 };
        wrote(on, *scope, path, Permissions::from_mode(mode), bytes.clone()).await?;
    }
    Ok(())
}

async fn wrote(on: On<'_>, scope: Scope, path: &Path, mode: Permissions, bytes: Vec<u8>) -> Result<(), DriverError> {
    let raised = || !rustix::process::geteuid().is_root();
    match (on, scope) {
        (On::Machine(machine), Scope::User | Scope::System) => ssh::written(machine, path, &mode, scope, &bytes).await,
        (On::Here(_), Scope::System) if raised() => {
            let (octal, size) = (format!("{:o}", mode.mode() & 0o7777), bytes.len().to_string());
            let arguments = [OsStr::new("-c"), OsStr::new(ssh::STAGED), OsStr::new("sh"), path.as_os_str(), OsStr::new(&octal), OsStr::new(&size)];
            succeeded(ran(on, command(on, scope, "sh").args(arguments), &bytes).await?).map(drop)
        }
        (On::Here(_), Scope::User | Scope::System) => {
            let path = path.to_owned();
            Ok(task::spawn_blocking(move || written(&path, mode, bytes.as_slice())).await.map_err(io::Error::from)??)
        }
    }
}

async fn removed(on: On<'_>, scope: Scope, paths: impl IntoIterator<Item = PathBuf>) -> Result<(), DriverError> {
    succeeded(ran(on, command(on, scope, "rm").arg("-rf").args(paths), &[]).await?).map(drop)
}

fn command(on: On<'_>, scope: Scope, program: &str) -> Command {
    match (on, scope) {
        (On::Here(_), Scope::System) if !rustix::process::geteuid().is_root() => {
            let mut sudo = Command::new("sudo");
            if !io::stdin().is_terminal() {
                sudo.arg("-n");
            }
            sudo.arg(program);
            sudo
        }
        (On::Machine(_), Scope::System) => {
            let [shell, raise @ ..] = ssh::RAISED;
            let mut raised = Command::new(shell);
            raised.args(raise).arg(program);
            raised
        }
        (On::Here(_) | On::Machine(_), Scope::User) | (On::Here(_), Scope::System) => Command::new(program),
    }
}

async fn ran(on: On<'_>, command: &mut Command, input: &[u8]) -> Result<(String, Output), DriverError> {
    let std = command.as_std();
    let line = ssh::spoken(iter::chain([std.get_program()], std.get_args()));
    let text = line.display().to_string();
    match on {
        On::Machine(machine) => {
            let Ran { out, err, status } = ssh::ran(machine, line.as_encoded_bytes(), input).await?;
            let [code, ..] = status.min(u32::from(u8::MAX)).to_le_bytes();
            Ok((text, Output { status: ExitStatus::from_raw(i32::from(code) << 8), stdout: out, stderr: err }))
        }
        On::Here(_) => {
            let unrun = |source| DriverError::Unrun { command: text.clone(), source };
            let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(unrun)?;
            let mut stdin = child.stdin.take();
            let feeding = async move {
                match &mut stdin {
                    Some(pipe) => pipe.write_all(input).await,
                    None => Ok(()),
                }
            };
            let (fed, output) = future::join(feeding, child.wait_with_output()).await;
            let output = output.map_err(unrun)?;
            match fed {
                Err(closed) if closed.kind() == io::ErrorKind::BrokenPipe => {}
                sent => sent.map_err(unrun)?,
            }
            Ok((text, output))
        }
    }
}

fn succeeded((command, output): (String, Output)) -> Result<Output, DriverError> { if output.status.success() { Ok(output) } else { Err(DriverError::Failed { command, output }) } }

// --- [COMPOSITION] ---------------------------------------------------------------------

mod launchd;
mod systemd;
