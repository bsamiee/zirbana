use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{Metadata, Permissions};
use std::io::{self, IsTerminal as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use futures::{StreamExt as _, future, stream};
use gix::config::tree::Core;
use hex::FromHex as _;
use hmac_sha256::Hash;
use http::header::HOST;
use http::{Request, StatusCode};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use rustix::fs::Access;
use rustix::io::Errno;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::task;
use tokio::time::error::Elapsed;
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_util::either::Either;
use validated::Validated;
use zirbana_document::{Binary, Daemon, Http, HttpPath, Name, Os, Probe, Program, Ready, Scope};
use zirbana_plan::{EngineHome, OWN, Own, Subfolder, kept};
use zirbana_planner::supervisor::{Change, File, Kind, Observed, Shown, State, folder, prefixed, uploaded};
use zirbana_planner::tend::{Entry, Held, Trim};
use zirbana_ssh::{CommandOutput, Connection};

use crate::{At, Call, DriverError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum On<'machine> {
    Here(Os),
    Machine(&'machine Connection),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn answered(on: On<'_>, scope: Scope, name: &str, ready: &Ready<NonZero<u16>>) -> Result<(), DriverError> {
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
                    let opened = match zirbana_ssh::direct(machine, v4).await {
                        Err(zirbana_ssh::SshError::ChannelOpen { host: _, address: _ }) => zirbana_ssh::direct(machine, v6).await.map(|stream| (stream, v6)),
                        opened => opened.map(|stream| (stream, v4)),
                    };
                    let (stream, at) = opened?;
                    (Either::Right(stream), at)
                }
            };
            let Some(path) = path else { return Ok::<_, DriverError>(()) };
            let request = Request::get(path.as_ref()).header(HOST, at.to_string()).body(String::new()).map_err(|source| DriverError::Request { call: call(), source })?;
            let answer = zirbana_docker::exchanged(stream, &zirbana_docker::Call::Probe { port }, request).await?;
            (answer.status() < StatusCode::BAD_REQUEST).ok_or_else(|| DriverError::Answered { call: call(), status: answer.status(), body: String::from_utf8_lossy(answer.body()).into_owned() })
        };
        time::timeout(within, tried).await.map_err(|Elapsed { .. }| DriverError::Stalled { call: call(), within }).flatten()
    }
    let (probe, within) = match ready {
        Ready::Probe { probe, within } => (probe, Duration::from(*within)),
        Ready::Notify => return Ok(()),
    };
    let ends = Instant::now() + within;
    let mut ticks = time::interval(TRY);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let left = ends.saturating_duration_since(Instant::now()).max(TRY);
        let tried = match probe {
            Probe::Tcp(port) => reached(on, *port, None, left).await,
            Probe::Http(Http { port, path }) => reached(on, *port, Some(path), left).await,
            Probe::Exec(exec) => {
                let mut checking = command(on, scope, "env");
                checking.arg(format!("PATH={}", os(on).default_path())).args(exec.iter());
                let stalled = DriverError::Stalled { call: Call::Command { command: format!("{:?}", checking.as_std()) }, within: left };
                time::timeout(left, ran(on, &mut checking, &[])).await.map_err(|Elapsed { .. }| stalled).flatten().and_then(|answer| succeeded(on, answer)).map(drop)
            }
        };
        let Err(last) = tried else { return Ok(()) };
        if Instant::now() >= ends {
            return Err(DriverError::Missed { name: name.to_owned(), within, source: Box::new(last) });
        }
    }
}

pub async fn observed<K>(on: On<'_>, home: &Path, backend: &Name, environment: &Name, wanted: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<Observed, NEVec<DriverError>> {
    let prefix = prefixed(backend, environment);
    let places = [Scope::User, Scope::System].into_iter().flat_map(|scope| [folder(os(on), EngineHome::new(scope, home)), kept(EngineHome::new(scope, home), Own::In(Subfolder::Daemons))]);
    let filing = stream::iter(places).map(async |place| named(on, &place, &prefix).await).buffer_unordered(bound.get()).collect::<Vec<_>>();
    let uploads = wanted.iter().filter_map(|daemon| uploaded(&prefix, daemon, home));
    let digesting = stream::iter(uploads).map(async |(copy, source)| {
        let (copied, sourced) = future::join(digested(on, &copy), hashed(&source)).await;
        Validated::from(copied).map2(Validated::from(sourced), |held, stated| [(copy, held), (source, stated)])
    });
    let (filed, digests) = future::join(filing, digesting.buffer_unordered(bound.get()).collect::<Vec<_>>()).await;
    let digests = digests.into_iter().collect::<Validated<Vec<_>, _>>();
    let digests = digests.map(|pairs| pairs.into_iter().flatten().filter_map(|(path, digest)| Some((path, digest?))).collect::<BTreeMap<_, _>>());
    let listing = async {
        let held = filed.into_iter().collect::<Validated<Vec<_>, _>>().ok()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let (loaded, nofile) = match on {
            On::Here(Os::Macos) => (launchd::observed(&prefix, bound).await?, None),
            On::Here(Os::Linux) | On::Machine(_) => systemd::observed(on, home, &prefix, &held, bound).await?,
        };
        Ok::<_, NEVec<DriverError>>((held, loaded, nofile))
    };
    let read = match listing.await {
        Ok(read) => Validated::Good(read),
        Err(errors) => Validated::Fail(errors),
    };
    read.map2(digests, |(held, loaded, nofile), digests| Observed { held, loaded, digests, nofile }).ok()
}

pub async fn shown(on: On<'_>, scope: Scope, name: &str) -> Result<Shown, DriverError> {
    match on {
        On::Here(Os::Macos) => launchd::shown(scope, name).await,
        On::Here(Os::Linux) | On::Machine(_) => systemd::shown(on, scope, name).await,
    }
}

pub async fn timed(on: On<'_>, scope: Scope, name: &str) -> Result<Option<State>, DriverError> {
    let On::Here(Os::Macos) = on else { return systemd::timed(on, scope, name).await };
    Ok(Some(shown(on, scope, name).await?.status.into()))
}

pub async fn found<K>(on: On<'_>, folders: &str, daemons: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<BTreeMap<(Scope, String), PathBuf>, NEVec<DriverError>> {
    const SEARCH: &str = r#"program=$1; shift; for folder do test -f "$folder/$program" && test -x "$folder/$program" && { printf %s "$folder/$program"; exit 0; }; done; exit 3"#;
    let bare = daemons.iter().filter_map(|daemon| match (&daemon.command.program, &daemon.binary) {
        (Program::Bare(program), Binary::Present) => Some((daemon.scope, program.to_string())),
        (Program::Bare(_), Binary::File(_)) | (Program::Absolute(_), Binary::Present | Binary::File(_)) => None,
    });
    let bare = bare.collect::<BTreeSet<_>>();
    let On::Machine(_) = on else {
        let folders = env::split_paths(folders).collect::<Vec<_>>();
        let searched = task::spawn_blocking(move || {
            let runs = |scope: Scope, file: &Path| match (scope, fs_err::metadata(file), rustix::fs::access(file, Access::EXEC_OK)) {
                (Scope::User | Scope::System, Ok(held), _) if !held.is_file() => Ok(false),
                (Scope::User, Ok(_), Ok(())) => Ok(true),
                (Scope::User, Ok(_), Err(Errno::ACCESS)) => Ok(false),
                (Scope::User, Ok(_), Err(refused)) => Err(io::Error::from(refused)),
                (Scope::System, Ok(held), _) => Ok(held.mode() & 0o111 != 0),
                (Scope::User | Scope::System, Err(absent), _) if matches!(absent.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied) => Ok(false),
                (Scope::User | Scope::System, Err(failed), _) => Err(failed),
            };
            let first = |scope: Scope, program: &str| folders.iter().map(|folder| folder.join(program)).find_map(|file| runs(scope, &file).map(|runnable| runnable.then_some(file)).transpose());
            bare.into_iter().filter_map(|(scope, program)| first(scope, &program).map(|located| located.map(|file| ((scope, program), file)))).collect::<Validated<BTreeMap<_, _>, _>>()
        });
        return searched.await.map_err(io::Error::from).map_err(DriverError::from)?.ok().map_err(|failed| failed.into_nonempty_iter().map(DriverError::from).collect());
    };
    let searched = stream::iter(bare).map(async |(scope, program): (Scope, String)| -> Result<Option<((Scope, String), PathBuf)>, DriverError> {
        let mut search = command(on, scope, "sh");
        search.args(["-c", SEARCH, "sh", &program]).args(env::split_paths(folders));
        match ran(on, &mut search, &[]).await? {
            (_, CommandOutput { stdout: _, stderr: _, status: 3 }) => Ok(None),
            answer => Ok(Some(((scope, program), PathBuf::from(OsString::from_vec(succeeded(on, answer)?.stdout))))),
        }
    });
    let searched = searched.buffer_unordered(bound.get()).collect::<Vec<_>>().await;
    searched.into_iter().filter_map(Result::transpose).collect::<Validated<BTreeMap<_, _>, _>>().ok()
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

pub async fn digested(on: On<'_>, path: &Path) -> Result<Option<[u8; 32]>, DriverError> {
    const HASHED: &str = r#"test -e "$1" || exit 3; exec sha256sum < "$1""#;
    let On::Machine(_) = on else { return hashed(path).await };
    let mut hashing = command(on, Scope::System, "sh");
    hashing.args([OsStr::new("-c"), OsStr::new(HASHED), OsStr::new("sh"), path.as_os_str()]);
    let (line, answer) = match ran(on, &mut hashing, &[]).await? {
        (_, CommandOutput { stdout: _, stderr: _, status: 3 }) => return Ok(None),
        (line, answer) => (line.clone(), succeeded(on, (line, answer))?),
    };
    let printed = answer.stdout.get(..64).unwrap_or(&answer.stdout);
    <[u8; 32]>::from_hex(printed).map(Some).map_err(|source| DriverError::Undigested { at: at(on), command: line, source })
}

pub async fn contents(on: On<'_>, paths: impl IntoIterator<Item = &Path>) -> Result<BTreeMap<PathBuf, Vec<u8>>, DriverError> {
    async fn catted(on: On<'_>, path: &Path) -> Result<Option<Vec<u8>>, DriverError> {
        const CAT: &str = r#"test -e "$1" || exit 3; exec cat "$1""#;
        match ran(on, command(on, Scope::System, "sh").args([OsStr::new("-c"), OsStr::new(CAT), OsStr::new("sh"), path.as_os_str()]), &[]).await? {
            (_, CommandOutput { stdout: _, stderr: _, status: 3 }) => Ok(None),
            answer => Ok(Some(succeeded(on, answer)?.stdout)),
        }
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

pub async fn held(os: Os, home: EngineHome<'_>) -> Result<Held, DriverError> {
    let standing = |exists: bool| if exists { Entry::Standing } else { Entry::Gone };
    let staged = |file: PathBuf, metadata: &Metadata| -> Result<Entry, DriverError> {
        let modified = Timestamp::try_from(metadata.modified()?).map_err(|source| DriverError::Modified { file, source })?;
        Ok(Entry::Staging { modified })
    };
    let walked = move |folder: PathBuf, metadata: Metadata| -> Result<Entry, DriverError> {
        let config = folder.join("config");
        let file = fs_err::exists(&config)?.then(|| gix::config::File::from_path_no_includes(config, gix::config::Source::Local)).transpose()?;
        match file.as_ref().and_then(|file| file.string(&Core::WORKTREE)) {
            Some(worktree) => Ok(standing(fs_err::exists(gix::path::from_bstring(worktree)?)?)),
            None => staged(folder, &metadata),
        }
    };
    let rooted = move |entry: PathBuf, metadata: Metadata| -> Result<Entry, DriverError> {
        if entry.file_name().is_some_and(|name| name.as_bytes().starts_with(b".")) {
            return staged(entry, &metadata);
        }
        Ok(standing(fs_err::exists(OsStr::from_bytes(&fs_err::read(entry)?))?))
    };
    let listed = async |subfolder: Subfolder, kind: fn(&Metadata) -> bool| {
        let found = entries(&kept(home, Own::In(subfolder))).await?.into_iter().filter(move |(_, metadata)| kind(metadata));
        Ok::<_, DriverError>(found.filter_map(|(path, metadata)| Some((path.file_name()?.to_str()?.to_owned(), path, metadata))).collect::<Vec<_>>())
    };
    let (repositories, recorded) = (listed(Subfolder::Snapshots, Metadata::is_dir).await?, listed(Subfolder::Roots, Metadata::is_file).await?);
    let read = task::spawn_blocking(move || {
        let snapshots = repositories.into_iter().map(|(key, path, metadata)| Ok((key, walked(path, metadata)?))).collect::<Result<BTreeMap<_, _>, DriverError>>()?;
        let roots = recorded.into_iter().map(|(key, path, metadata)| Ok((key, rooted(path, metadata)?))).collect::<Result<BTreeMap<_, _>, DriverError>>()?;
        Ok::<_, DriverError>((snapshots, roots))
    });
    let (snapshots, roots) = read.await.map_err(io::Error::from)??;
    let engines = entries(&kept(home, Own::In(Subfolder::Engine))).await?;
    let copies = engines.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
    let copies = copies.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), kept(home, Own::Engine { version })))).collect();
    let mut jobs = named(On::Here(os), &folder(os, home), OWN).await?;
    jobs.append(&mut named(On::Here(os), &kept(home, Own::In(Subfolder::Daemons)), OWN).await?);
    let logs = listed(Subfolder::Logs, Metadata::is_file).await?.into_iter().map(|(file, _, metadata)| (file, metadata.len())).collect();
    Ok(Held { copies, jobs, logs, snapshots, roots })
}

pub async fn tidied(home: EngineHome<'_>, trim: Trim, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let gone = |removal: io::Result<()>| match removal {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removal => Ok::<_, DriverError>(removal?),
    };
    let Trim { copies, rotated, removed, snapshots, roots } = trim;
    let engines = copies.iter().map(|version| kept(home, Own::In(Subfolder::Engine)).join(version));
    let folders = iter::chain(engines, snapshots.iter().map(|key| kept(home, Own::Snapshot { key })));
    let folders = stream::iter(folders).map(async |folder| gone(fs_err::tokio::remove_dir_all(folder).await));
    let within = |subfolder: Subfolder| move |file: String| kept(home, Own::In(subfolder)).join(file);
    let files = iter::chain(removed.into_iter().map(within(Subfolder::Logs)), roots.into_iter().map(within(Subfolder::Roots)));
    let files = stream::iter(files).map(async |file| gone(fs_err::tokio::remove_file(file).await));
    let rotations = stream::iter(rotated).map(async |(name, count)| {
        let log = kept(home, Own::Log { name: &name });
        for number in (1..count).rev() {
            gone(fs_err::tokio::rename(log.with_added_extension(number.to_string()), log.with_added_extension((number + 1).to_string())).await)?;
        }
        let truncated = task::spawn_blocking(move || {
            let mut live = fs_err::OpenOptions::new().read(true).write(true).open(&log)?;
            let mode = live.metadata()?.permissions();
            zirbana_docker::staged(&log.with_added_extension("1"), mode.mode(), &mut live)?;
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

async fn hashed(path: &Path) -> Result<Option<[u8; 32]>, DriverError> {
    let path = path.to_owned();
    let read = task::spawn_blocking(move || match fs_err::read(&path) {
        Ok(bytes) => Ok(Some(Hash::hash(&bytes))),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(failed) => Err(failed),
    });
    Ok(read.await.map_err(io::Error::from)??)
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
            let listed = succeeded(on, ran(on, command(on, Scope::System, "sh").args(arguments), &[]).await?)?;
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

async fn laid(on: On<'_>, home: &Path, change: &Change, files: &BTreeMap<PathBuf, File>) -> Result<(), DriverError> {
    let Change { name, scope, act: _, upload, ready: _ } = change;
    removed(on, *scope, [kept(EngineHome::new(*scope, home), Own::Uploads { name })]).await?;
    if let Some(upload) = upload {
        placed(on, *scope, upload).await?;
    }
    succeeded(on, ran(on, command(on, *scope, "mkdir").arg("-p").arg(kept(EngineHome::new(*scope, home), Own::In(Subfolder::Logs))), &[]).await?)?;
    for (path, File { kind, bytes }) in files {
        let mode = match kind {
            Kind::Service | Kind::Timer => 0o644,
            Kind::List | Kind::Environment => 0o600,
        };
        wrote(on, *scope, path, Permissions::from_mode(mode), bytes.clone()).await?;
    }
    Ok(())
}

async fn wrote(on: On<'_>, scope: Scope, path: &Path, mode: Permissions, bytes: Vec<u8>) -> Result<(), DriverError> {
    let raised = || !rustix::process::geteuid().is_root();
    match (on, scope) {
        (On::Machine(machine), Scope::User | Scope::System) => zirbana_ssh::written(machine, path, &mode, scope, &bytes).await.map_err(DriverError::from),
        (On::Here(_), Scope::System) if raised() => {
            let (octal, size) = (format!("{:o}", mode.mode() & 0o7777), bytes.len().to_string());
            let arguments = [OsStr::new("-c"), OsStr::new(zirbana_ssh::STAGED), OsStr::new("sh"), path.as_os_str(), OsStr::new(&octal), OsStr::new(&size)];
            succeeded(on, ran(on, command(on, scope, "sh").args(arguments), &bytes).await?).map(drop)
        }
        (On::Here(_), Scope::User | Scope::System) => {
            let path = path.to_owned();
            Ok(task::spawn_blocking(move || zirbana_docker::staged(&path, mode.mode(), bytes.as_slice())).await.map_err(io::Error::from)??)
        }
    }
}

async fn removed(on: On<'_>, scope: Scope, paths: impl IntoIterator<Item = PathBuf>) -> Result<(), DriverError> {
    succeeded(on, ran(on, command(on, scope, "rm").arg("-rf").args(paths), &[]).await?).map(drop)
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
            let [shell, raise @ ..] = zirbana_ssh::RAISED;
            let mut raised = Command::new(shell);
            raised.args(raise).arg(program);
            raised
        }
        (On::Here(_) | On::Machine(_), Scope::User) | (On::Here(_), Scope::System) => Command::new(program),
    }
}

async fn ran(on: On<'_>, command: &mut Command, input: &[u8]) -> Result<(String, CommandOutput), DriverError> {
    let text = format!("{:?}", command.as_std());
    if let On::Machine(machine) = on {
        let std = command.as_std();
        return Ok((text, zirbana_ssh::ran(machine, iter::chain([std.get_program()], std.get_args()), input).await?));
    }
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
    match output.status.code() {
        Some(code) => Ok((text, CommandOutput { stdout: output.stdout, stderr: output.stderr, status: code.cast_unsigned() })),
        None => Err(DriverError::ended(text, output.status, &output.stderr)),
    }
}

fn succeeded(on: On<'_>, read: (String, CommandOutput)) -> Result<CommandOutput, DriverError> { if read.1.status == 0 { Ok(read.1) } else { Err(failed(on, read)) } }

fn failed(on: On<'_>, (command, CommandOutput { stdout: _, stderr, status }): (String, CommandOutput)) -> DriverError {
    DriverError::Exited { at: at(on), command, status: i64::from(status), said: String::from_utf8_lossy_owned(stderr) }
}

fn at(on: On<'_>) -> At {
    match on {
        On::Here(_) => At::Here,
        On::Machine(machine) => At::Host(machine.host().to_owned()),
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

mod launchd;
mod systemd;
