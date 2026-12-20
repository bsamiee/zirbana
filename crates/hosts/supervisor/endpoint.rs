use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::io::{self, BufRead, BufReader, IsTerminal};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::{env, path};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::future::OptionFuture;
use futures::{Stream, StreamExt, TryStreamExt, future, stream};
use hex::FromHex;
use hmac_sha256::Hash;
use hyper::body::Bytes;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rustix::fs::Access;
use rustix::io::Errno;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::task;
use tokio_util::io::ReaderStream;
use validated::Validated;
use zirbana_document::host::paths::{EngineHome, Location};
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::{Binary, Daemon};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::{CommandOutput, Privilege};
use zirbana_ssh::file::WriteOptions;

use crate::error::SupervisorError;
use crate::jobs::{Change, File, JobKey, Kind};

#[derive(Debug, Clone, Copy)]
pub enum Endpoint<'machine> {
    Here(Os),
    Machine(&'machine Connection),
}

#[derive(Debug)]
pub(crate) struct Invocation {
    scope: Scope,
    program: OsString,
    arguments: Vec<OsString>,
}

impl Invocation {
    pub(crate) fn arg(&mut self, argument: impl AsRef<OsStr>) -> &mut Self { self.args([argument]) }

    pub(crate) fn args(&mut self, arguments: impl IntoIterator<Item = impl AsRef<OsStr>>) -> &mut Self {
        self.arguments.extend(arguments.into_iter().map(|word| word.as_ref().to_owned()));
        self
    }

    pub(crate) fn describe(&self) -> String { format!("{} {:?}", self.program.display(), self.arguments) }

    fn local(&self) -> Command {
        let Self { scope, program, arguments } = self;
        let mut command = match scope {
            Scope::System if !rustix::process::geteuid().is_root() => {
                let mut sudo = Command::new("sudo");
                sudo.args((!io::stdin().is_terminal()).then_some("-n")).arg(program);
                sudo
            }
            Scope::User | Scope::System => Command::new(program),
        };
        command.args(arguments).kill_on_drop(true);
        command
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn discover_programs<K>(on: Endpoint<'_>, folders: &str, daemons: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<BTreeMap<(Scope, String), PathBuf>, NEVec<SupervisorError>> {
    const SEARCH: &str = r#"
        folders=$1; shift
        for program do
            remaining=$folders
            while :; do
                folder=${remaining%%:*}
                candidate=${folder:-.}/$program
                if test -f "$candidate" && test -x "$candidate"; then
                    case $candidate in /*) ;; *) candidate=$PWD/$candidate;; esac
                    printf '%s\0%s\0' "$program" "$candidate"
                    break
                fi
                case $remaining in *:*) remaining=${remaining#*:};; *) break;; esac
            done
        done"#;
    let bare = daemons.iter().filter(|daemon| matches!(daemon.binary, Binary::Present)).filter_map(|daemon| Some((daemon.scope, daemon.command.program.bare()?.to_owned())));
    let bare = bare.collect::<BTreeSet<_>>();
    let runs = |scope: Scope, file: &Path| match (scope, fs_err::metadata(file), rustix::fs::access(file, Access::EXEC_OK)) {
        (Scope::User | Scope::System, Ok(held), _) if !held.is_file() => Ok(false),
        (Scope::User, Ok(_), Ok(())) => Ok(true),
        (Scope::User, Ok(_), Err(Errno::ACCESS)) => Ok(false),
        (Scope::User, Ok(_), Err(refused)) => Err(io::Error::from(refused)),
        (Scope::System, Ok(held), _) => Ok(held.mode() & 0o111 != 0),
        (Scope::User | Scope::System, Err(absent), _) if matches!(absent.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::PermissionDenied) => Ok(false),
        (Scope::User | Scope::System, Err(failed), _) => Err(failed),
    };
    let paths = env::split_paths(folders).collect::<Vec<_>>();
    let first = move |scope: Scope, program: &str| {
        paths.iter().map(|folder| folder.join(program)).find_map(|file| runs(scope, &file).and_then(|runnable| runnable.then(|| path::absolute(file)).transpose()).transpose())
    };
    let locate = move |(scope, program): (Scope, String)| first(scope, &program).map(|located| located.map(|file| ((scope, program), file)));
    match on {
        Endpoint::Here(_) => {
            let searched = task::spawn_blocking(move || bare.into_iter().filter_map(locate).collect::<Validated<BTreeMap<_, _>, _>>());
            searched.await.map_err(io::Error::from).map_err(SupervisorError::from)?.ok().map_err(|failed| failed.into_nonempty_iter().map(SupervisorError::from).collect())
        }
        Endpoint::Machine(_) => {
            let grouped = zirbana_document::error::grouped::<_, _, Vec<_>>(bare.into_iter().map(|(scope, name)| (scope, [name])));
            let searched = stream::iter(grouped).map(async |(scope, names): (Scope, Vec<String>)| {
                let mut search = command(on, scope, "sh");
                search.args(["-c", SEARCH, "sh", folders]).args(names);
                let answer = succeeded(on, ran(on, &search, &[]).await?)?;
                let mut fields = answer.stdout.split_inclusive(|&byte| byte == 0);
                iter::from_fn(|| {
                    fields.next().map(|name| {
                        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid executable discovery response");
                        let name = name.strip_suffix(&[0]).and_then(|name| core::str::from_utf8(name).ok()).ok_or_else(invalid)?;
                        let file = fields.next().and_then(|file| file.strip_suffix(&[0])).ok_or_else(invalid)?;
                        Ok(((scope, name.to_owned()), PathBuf::from(OsStr::from_bytes(file))))
                    })
                })
                .collect::<Result<Vec<_>, SupervisorError>>()
            });
            searched.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>().map(|results| results.into_iter().flatten().collect()).ok()
        }
    }
}

pub async fn install_executable(on: Endpoint<'_>, scope: Scope, source: &Path, copy: &Path) -> Result<(), SupervisorError> {
    let options = WriteOptions { mode: 0o755, privilege: privilege(scope), create_new: false };
    match on {
        Endpoint::Machine(machine) => {
            let opened = fs_err::tokio::File::open(source).await?;
            let size = usize::try_from(opened.metadata().await?.len()).map_err(io::Error::other)?;
            machine.write_stream(copy, size, opened, options).await.map_err(SupervisorError::from)
        }
        Endpoint::Here(_) => write(on, copy, options, fs_err::tokio::read(source).await?).await,
    }
}

pub(crate) async fn digested(on: Endpoint<'_>, scope: Scope, path: &Path) -> Result<Option<[u8; 32]>, SupervisorError> {
    async fn native(on: Endpoint<'_>, scope: Scope, path: &Path) -> Result<Option<[u8; 32]>, SupervisorError> {
        let script = match os(on) {
            Os::Linux => r#"test -e "$1" || exit 3; test -r "$1" || exit 77; exec sha256sum < "$1""#,
            Os::Macos => r#"test -e "$1" || exit 3; test -r "$1" || exit 77; exec shasum -a 256 < "$1""#,
        };
        let arguments = [OsStr::new("-c"), OsStr::new(script), OsStr::new("sh"), path.as_os_str()];
        let hash = async |job_scope| ran(on, command(on, job_scope, "sh").args(arguments), &[]).await;
        let answer = match hash(Scope::User).await? {
            (_, CommandOutput { status: 77, .. }) if scope == Scope::System => hash(scope).await?,
            answer => answer,
        };
        match answer {
            (_, CommandOutput { stdout: _, stderr: _, status: 3 }) => Ok(None),
            (line, answer) => {
                let answer = succeeded(on, (line.clone(), answer))?;
                let host = match on {
                    Endpoint::Here(_) => "localhost",
                    Endpoint::Machine(machine) => machine.host(),
                };
                let undigested = |source| SupervisorError::Undigested { host: host.to_owned(), command: line, source };
                let printed = answer.stdout.get(..64).unwrap_or(&answer.stdout);
                <[u8; 32]>::from_hex(printed).map(Some).map_err(undigested)
            }
        }
    }
    match on {
        Endpoint::Machine(_) => native(on, scope, path).await,
        Endpoint::Here(_) => match hashed(path).await {
            Err(SupervisorError::Io(failure)) if scope == Scope::System && failure.kind() == io::ErrorKind::PermissionDenied => native(on, scope, path).await,
            result => result,
        },
    }
}

pub async fn contents(on: Endpoint<'_>, scope: Scope, paths: impl IntoIterator<Item = &Path>) -> Result<BTreeMap<PathBuf, Vec<u8>>, SupervisorError> {
    let paths = paths.into_iter().collect::<Vec<_>>();
    match (on, paths.as_slice()) {
        (_, []) => Ok(BTreeMap::new()),
        (Endpoint::Machine(_), paths) => read_batch(on, scope, "files", paths.iter().copied().map(Path::as_os_str)).await,
        (Endpoint::Here(_), paths) => {
            let read = stream::iter(paths.iter().copied())
                .then(async |path| match fs_err::tokio::read(path).await {
                    Ok(bytes) => Ok(Some((path.to_owned(), bytes))),
                    Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
                    Err(failed) => Err(failed),
                })
                .try_filter_map(|entry| core::future::ready(Ok(entry)))
                .try_collect()
                .await;
            match read {
                Err(failed) if scope == Scope::System && failed.kind() == io::ErrorKind::PermissionDenied => read_batch(on, scope, "files", paths.iter().copied().map(Path::as_os_str)).await,
                result => result.map_err(SupervisorError::from),
            }
        }
    }
}

async fn read_batch(on: Endpoint<'_>, scope: Scope, selection: &str, arguments: impl IntoIterator<Item = &OsStr>) -> Result<BTreeMap<PathBuf, Vec<u8>>, SupervisorError> {
    const READ: &str = r#"
        set -e
        emit() {
            test -r "$1" || { printf 'cannot read %s\n' "$1" >&2; exit 77; }
            printf '%s\0' "$1"
            base64 < "$1"
            printf '\0'
        }
        case "$1" in
            files) shift; for path do test ! -e "$path" || emit "$path"; done;;
            directory)
                directory=$2 prefix=$3 systemd=$4
                test -d "$directory" || exit 0
                test -r "$directory" && test -x "$directory" || exit 77
                masked=$(printf '/dev/null\nx')
                for path in "$directory"/* "$directory"/.[!.]* "$directory"/..?*; do
                    case ${path##*/} in
                        "$prefix"*)
                            if test -L "$path"; then
                                if test "$systemd" = 1; then
                                    case ${path##*/} in
                                        *.service|*.timer)
                                            if target=$(readlink -- "$path" 2>/dev/null && printf x) && test "$target" = "$masked"; then
                                                printf '%s\0\0' "$path"
                                            fi;;
                                    esac
                                fi
                            elif test -f "$path"; then
                                emit "$path"
                            fi;;
                    esac
                done;;
        esac"#;
    let arguments = arguments.into_iter().collect::<Vec<_>>();
    let read = |read_scope| {
        let mut invocation = command(on, read_scope, "sh");
        invocation.args(["-c", READ, "sh", selection]).args(&arguments);
        async move { ran(on, &invocation, &[]).await }
    };
    let answer = match read(Scope::User).await? {
        (_, CommandOutput { status: 77, .. }) if scope == Scope::System => read(scope).await?,
        answer => answer,
    };
    let bytes = succeeded(on, answer)?.stdout;
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid supervisor file response");
    let mut fields = bytes.split_inclusive(|&byte| byte == 0);
    iter::from_fn(|| {
        fields.next().map(|path| {
            let path = path.strip_suffix(&[0]).ok_or_else(invalid)?;
            let raw = fields.next().and_then(|raw| raw.strip_suffix(&[0])).ok_or_else(invalid)?;
            let contents = STANDARD.decode(raw.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect::<Vec<_>>()).map_err(io::Error::other)?;
            Ok((PathBuf::from(OsStr::from_bytes(path)), contents))
        })
    })
    .collect::<io::Result<_>>()
    .map_err(SupervisorError::from)
}

pub(crate) const fn os(on: Endpoint<'_>) -> Os {
    match on {
        Endpoint::Here(os) => os,
        Endpoint::Machine(_) => Os::Linux,
    }
}

async fn hashed(path: &Path) -> Result<Option<[u8; 32]>, SupervisorError> {
    let path = path.to_owned();
    let read = task::spawn_blocking(move || {
        let mut file = match fs_err::File::open(&path) {
            Ok(open) => BufReader::new(open),
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(failed) => return Err(failed),
        };
        let mut hash = Hash::new();
        loop {
            let available = file.fill_buf()?;
            let length = available.len();
            match length {
                0 => break Ok(Some(hash.finalize())),
                _ => {
                    hash.update(available);
                    file.consume(length);
                }
            }
        }
    });
    Ok(read.await.map_err(io::Error::from)??)
}

pub(crate) async fn named(on: Endpoint<'_>, scope: Scope, place: &Path, prefix: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, SupervisorError> {
    fn existing<T>(result: io::Result<T>) -> io::Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(failed) => Err(failed),
        }
    }
    let platform = os(on);
    let remote = || read_batch(on, scope, "directory", [place.as_os_str(), OsStr::new(prefix), OsStr::new(if platform == Os::Linux { "1" } else { "0" })]);
    match on {
        Endpoint::Here(_) => {
            let folder = place.to_owned();
            let head = prefix.as_bytes().to_vec();
            let listed = task::spawn_blocking(move || match fs_err::read_dir(&folder) {
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
                listing => listing?
                    .filter_map(|item| {
                        item.and_then(|entry| {
                            let path = entry.path();
                            let matched = entry.file_name().as_bytes().starts_with(&head);
                            matched
                                .then(|| match existing(entry.file_type())? {
                                    Some(kind) if kind.is_file() => Ok(Some((path, true))),
                                    Some(kind) if kind.is_symlink() && platform == Os::Linux && matches!(Kind::of(&path), Some(Kind::Service | Kind::Timer)) => {
                                        Ok(existing(fs_err::read_link(&path))?.filter(|target| target.as_path() == Path::new("/dev/null")).map(|_| (path, false)))
                                    }
                                    Some(_) | None => Ok(None),
                                })
                                .transpose()
                                .map(Option::flatten)
                        })
                        .transpose()
                    })
                    .collect::<io::Result<Vec<_>>>(),
            })
            .await
            .map_err(io::Error::from)?;
            match listed {
                Ok(found) => {
                    let (files, masked): (Vec<_>, Vec<_>) = found.into_iter().partition(|(_, readable)| *readable);
                    let mut read = contents(on, scope, files.iter().map(|(path, _)| path.as_path())).await?;
                    read.extend(masked.into_iter().map(|(path, _)| (path, Vec::new())));
                    Ok(read)
                }
                Err(failed) if scope == Scope::System && failed.kind() == io::ErrorKind::PermissionDenied => remote().await,
                Err(failed) => Err(failed.into()),
            }
        }
        Endpoint::Machine(_) => remote().await,
    }
}

pub(crate) async fn entries(place: &Path) -> Result<Vec<(PathBuf, Metadata)>, SupervisorError> {
    let place = place.to_owned();
    let listed = task::spawn_blocking(move || match fs_err::read_dir(&place) {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        listing => listing?
            .map(|read| {
                let entry = read?;
                Ok((entry.path(), entry.metadata()?))
            })
            .collect::<io::Result<Vec<_>>>(),
    });
    Ok(listed.await.map_err(io::Error::from)??)
}

pub(crate) async fn laid(on: Endpoint<'_>, home: &Path, change: &Change, files: &BTreeMap<PathBuf, File>) -> Result<(), SupervisorError> {
    let Change { job: JobKey { name, scope }, upload, .. } = change;
    OptionFuture::from(upload.as_ref().map(|upload| install_executable(on, *scope, &upload.1, &upload.0))).await.transpose()?;
    stream::iter(files.iter().map(Ok))
        .try_for_each(async |(path, File { kind, bytes })| {
            let mode = match kind {
                Kind::Service | Kind::Timer => 0o644,
                Kind::List | Kind::Environment => 0o600,
            };
            write(on, path, WriteOptions { mode, privilege: privilege(*scope), create_new: false }, bytes.clone()).await
        })
        .await?;
    match upload {
        Some(_) => Ok(()),
        None => removed(on, *scope, [EngineHome::new(*scope, home).path(Location::Uploads { name })]).await,
    }
}

pub(crate) async fn write(on: Endpoint<'_>, path: &Path, options: WriteOptions, bytes: Vec<u8>) -> Result<(), SupervisorError> {
    let scope = match options.privilege {
        Privilege::Login => Scope::User,
        Privilege::Root => Scope::System,
    };
    match on {
        Endpoint::Machine(machine) => machine.write_file(path, &bytes, options).await.map_err(SupervisorError::from),
        Endpoint::Here(_) if options.create_new || (scope == Scope::System && !rustix::process::geteuid().is_root()) => {
            let [program, arguments @ ..] = options.command(path, bytes.len());
            let result = ran(on, command(on, scope, &program).args(arguments), &bytes).await?;
            match result.1.status {
                status if options.create_new && WriteOptions::is_conflict(status) => Err(io::Error::new(io::ErrorKind::AlreadyExists, path.display().to_string()).into()),
                _ => succeeded(on, result).map(drop),
            }
        }
        Endpoint::Here(_) => {
            let path = path.to_owned();
            Ok(task::spawn_blocking(move || zirbana_files::replace(&path, options.mode, bytes.as_slice())).await.map_err(io::Error::from)??)
        }
    }
}

pub(crate) const fn privilege(scope: Scope) -> Privilege {
    match scope {
        Scope::User => Privilege::Login,
        Scope::System => Privilege::Root,
    }
}

pub(crate) async fn removed(on: Endpoint<'_>, scope: Scope, paths: impl IntoIterator<Item = PathBuf>) -> Result<(), SupervisorError> {
    let mut paths = paths.into_iter().peekable();
    OptionFuture::from(paths.peek().is_some().then(async move || succeeded(on, ran(on, command(on, scope, "rm").args(["-rf", "--"]).args(paths), &[]).await?).map(drop))).await.transpose().map(drop)
}

pub(crate) fn command(_on: Endpoint<'_>, scope: Scope, program: impl AsRef<OsStr>) -> Invocation { Invocation { scope, program: program.as_ref().to_owned(), arguments: Vec::new() } }

pub(crate) async fn ran(on: Endpoint<'_>, invocation: &Invocation, input: &[u8]) -> Result<(String, CommandOutput), SupervisorError> {
    let Invocation { scope, program, arguments } = invocation;
    let text = invocation.describe();
    match on {
        Endpoint::Machine(machine) => Ok((text, machine.run(iter::chain([program], arguments), input, privilege(*scope)).await?)),
        Endpoint::Here(_) => {
            let unrun = |source| SupervisorError::Unrun { command: text.clone(), source };
            let mut child = invocation.local().stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(unrun)?;
            let feeding = OptionFuture::from(child.stdin.take().map(async move |mut pipe| pipe.write_all(input).await));
            let (fed, output) = future::join(feeding, child.wait_with_output()).await;
            let output = output.map_err(unrun)?;
            match fed.transpose() {
                Err(closed) if closed.kind() == io::ErrorKind::BrokenPipe => Ok(None),
                sent => sent.map_err(unrun),
            }?;
            match output.status.code() {
                Some(code) => Ok((text, CommandOutput { stdout: output.stdout, stderr: output.stderr, status: code.cast_unsigned() })),
                None => Err(SupervisorError::ended(text, output.status, &output.stderr)),
            }
        }
    }
}

pub(crate) async fn output(on: Endpoint<'_>, invocation: Invocation) -> Result<impl Stream<Item = Result<Bytes, SupervisorError>> + use<>, SupervisorError> {
    match on {
        Endpoint::Machine(machine) => {
            let Invocation { scope, program, arguments } = invocation;
            let remote = machine.process(iter::chain([program], arguments), privilege(scope)).await?;
            Ok(future::Either::Left(ReaderStream::new(remote.checked_eof()).map_err(SupervisorError::from)))
        }
        Endpoint::Here(_) => {
            let text = invocation.describe();
            let mut child = invocation.local().stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|source| SupervisorError::Unrun { command: text.clone(), source })?;
            let reading = child.stdout.take().ok_or_else(|| io::Error::other("supervisor command has no output stream"))?;
            let errors = stream::once(async move {
                match child.wait_with_output().await {
                    Ok(output) if output.status.success() => None,
                    Ok(output) => Some(Err(SupervisorError::ended(text, output.status, &output.stderr))),
                    Err(source) => Some(Err(SupervisorError::Unrun { command: text, source })),
                }
            })
            .filter_map(core::future::ready);
            Ok(future::Either::Right(stream::select(ReaderStream::new(reading).map_err(SupervisorError::from), errors)))
        }
    }
}

pub(crate) fn succeeded(on: Endpoint<'_>, read: (String, CommandOutput)) -> Result<CommandOutput, SupervisorError> {
    match read {
        (_, output @ CommandOutput { status: 0, .. }) => Ok(output),
        answer => Err(failed(on, answer)),
    }
}

pub(crate) fn failed(on: Endpoint<'_>, (command, CommandOutput { stdout: _, stderr, status }): (String, CommandOutput)) -> SupervisorError {
    match on {
        Endpoint::Here(_) => SupervisorError::Exited { command, status: status.cast_signed(), said: String::from_utf8_lossy_owned(stderr) },
        Endpoint::Machine(machine) => zirbana_ssh::SshError::Exited { host: machine.host().to_owned(), command, status, said: String::from_utf8_lossy_owned(stderr) }.into(),
    }
}
