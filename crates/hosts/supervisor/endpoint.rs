use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::{Metadata, Permissions};
use std::io::{self, BufRead, BufReader, IsTerminal, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::{env, path};

use atomic_write_file::{AtomicWriteFile, unix};
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, future, stream};
use hex::FromHex;
use hmac_sha256::Hash;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rustix::fs::Access;
use rustix::io::Errno;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::task;
use validated::Validated;
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::{Binary, Daemon};
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::{CommandOutput, Privilege};
use zirbana_ssh::file::install_command;

use crate::jobs::{Change, File, JobKey, Kind};
use crate::error::SupervisorError;

#[derive(Debug, Clone, Copy)]
pub enum Endpoint<'machine> {
    Here(Os),
    Machine(&'machine Connection),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn discover_programs<K>(on: Endpoint<'_>, folders: &str, daemons: &[Daemon<K, Scope>], bound: NonZero<usize>) -> Result<BTreeMap<(Scope, String), PathBuf>, NEVec<SupervisorError>> {
    const SEARCH: &str = r#"program=$1; shift; for folder do test -f "$folder/$program" && test -x "$folder/$program" && { printf %s "$folder/$program"; exit 0; }; done; exit 3"#;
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
    let first = move |scope: Scope, program: &str| paths.iter().map(|folder| folder.join(program)).find_map(|file| runs(scope, &file).map(|runnable| runnable.then_some(file)).transpose());
    let locate = move |(scope, program): (Scope, String)| first(scope, &program).map(|located| located.map(|file| ((scope, program), file)));
    match on {
        Endpoint::Here(_) => {
            let searched = task::spawn_blocking(move || bare.into_iter().filter_map(locate).collect::<Validated<BTreeMap<_, _>, _>>());
            searched.await.map_err(io::Error::from).map_err(SupervisorError::from)?.ok().map_err(|failed| failed.into_nonempty_iter().map(SupervisorError::from).collect())
        }
        Endpoint::Machine(_) => {
            let searched = stream::iter(bare).map(async |(scope, program): (Scope, String)| -> Result<Option<((Scope, String), PathBuf)>, SupervisorError> {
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
    }
}

pub async fn install_executable(on: Endpoint<'_>, scope: Scope, source: &Path, copy: &Path) -> Result<(), SupervisorError> {
    let bytes = fs_err::tokio::read(source).await?;
    wrote(on, scope, copy, Permissions::from_mode(0o755), bytes).await
}

pub(crate) async fn digested(on: Endpoint<'_>, path: &Path) -> Result<Option<[u8; 32]>, SupervisorError> {
    const HASHED: &str = r#"test -e "$1" || exit 3; exec sha256sum < "$1""#;
    match on {
        Endpoint::Machine(machine) => {
            let mut hashing = command(on, Scope::System, "sh");
            hashing.args([OsStr::new("-c"), OsStr::new(HASHED), OsStr::new("sh"), path.as_os_str()]);
            match ran(on, &mut hashing, &[]).await? {
                (_, CommandOutput { stdout: _, stderr: _, status: 3 }) => Ok(None),
                (line, answer) => {
                    let answer = succeeded(on, (line.clone(), answer))?;
                    let undigested = |source| SupervisorError::Undigested { host: machine.host().to_owned(), command: line, source };
                    let printed = answer.stdout.get(..64).unwrap_or(&answer.stdout);
                    <[u8; 32]>::from_hex(printed).map(Some).map_err(undigested)
                }
            }
        }
        Endpoint::Here(_) => hashed(path).await,
    }
}

pub async fn contents(on: Endpoint<'_>, paths: impl IntoIterator<Item = &Path>) -> Result<BTreeMap<PathBuf, Vec<u8>>, SupervisorError> {
    async fn catted(on: Endpoint<'_>, path: &Path) -> Result<Option<Vec<u8>>, SupervisorError> {
        const CAT: &str = r#"test -e "$1" || exit 3; exec cat "$1""#;
        match ran(on, command(on, Scope::System, "sh").args([OsStr::new("-c"), OsStr::new(CAT), OsStr::new("sh"), path.as_os_str()]), &[]).await? {
            (_, CommandOutput { stdout: _, stderr: _, status: 3 }) => Ok(None),
            answer => Ok(Some(succeeded(on, answer)?.stdout)),
        }
    }
    stream::iter(paths)
        .then(async |path| {
            let read = match on {
                Endpoint::Here(_) => Some(fs_err::tokio::read(path).await),
                Endpoint::Machine(_) => None,
            };
            let answer = match read {
                Some(Ok(bytes)) => Ok(Some(bytes)),
                Some(Err(absent)) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
                Some(Err(failed)) if failed.kind() != io::ErrorKind::PermissionDenied => Err(failed.into()),
                Some(Err(_)) | None => catted(on, path).await,
            }?;
            Ok::<_, SupervisorError>(answer.map(|bytes| (path.to_owned(), bytes)))
        })
        .try_filter_map(|entry| core::future::ready(Ok(entry)))
        .try_collect()
        .await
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

pub(crate) async fn named(on: Endpoint<'_>, place: &Path, prefix: &str) -> Result<BTreeMap<PathBuf, Vec<u8>>, SupervisorError> {
    const FIND: &str = r#"test ! -d "$1" || exec find "$1" -mindepth 1 -maxdepth 1 -type f -name "$2*" -print0"#;
    let paths = match on {
        Endpoint::Here(_) => {
            let filed = entries(place).await?.into_iter().filter(|(path, metadata)| metadata.is_file() && path.file_name().is_some_and(|file| file.as_bytes().starts_with(prefix.as_bytes())));
            filed.map(|(path, _)| path).collect::<Vec<_>>()
        }
        Endpoint::Machine(_) => {
            let arguments = [OsStr::new("-c"), OsStr::new(FIND), OsStr::new("sh"), place.as_os_str(), OsStr::new(prefix)];
            let listed = succeeded(on, ran(on, command(on, Scope::System, "sh").args(arguments), &[]).await?)?;
            listed.stdout.split(|&byte| byte == 0).filter(|path| !path.is_empty()).map(|path| PathBuf::from(OsStr::from_bytes(path))).collect()
        }
    };
    contents(on, paths.iter().map(PathBuf::as_path)).await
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
            wrote(on, *scope, path, Permissions::from_mode(mode), bytes.clone()).await
        })
        .await?;
    match upload {
        Some(_) => Ok(()),
        None => removed(on, *scope, [kept(EngineHome::new(*scope, home), Own::Uploads { name })]).await,
    }
}

pub(crate) async fn wrote(on: Endpoint<'_>, scope: Scope, path: &Path, mode: Permissions, bytes: Vec<u8>) -> Result<(), SupervisorError> {
    let raised = || !rustix::process::geteuid().is_root();
    match (on, scope) {
        (Endpoint::Machine(machine), Scope::User | Scope::System) => {
            let privilege = match scope {
                Scope::User => Privilege::Login,
                Scope::System => Privilege::Root,
            };
            machine.write_file(path, &mode, privilege, &bytes).await.map_err(SupervisorError::from)
        }
        (Endpoint::Here(_), Scope::System) if raised() => {
            let [program, arguments @ ..] = install_command(path, &mode, bytes.len());
            succeeded(on, ran(on, command(on, scope, &program).args(arguments), &bytes).await?).map(drop)
        }
        (Endpoint::Here(_), Scope::User | Scope::System) => {
            let path = path.to_owned();
            Ok(task::spawn_blocking(move || staged(&path, mode.mode(), bytes.as_slice())).await.map_err(io::Error::from)??)
        }
    }
}

pub(crate) async fn removed(on: Endpoint<'_>, scope: Scope, paths: impl IntoIterator<Item = PathBuf>) -> Result<(), SupervisorError> {
    succeeded(on, ran(on, command(on, scope, "rm").arg("-rf").args(paths), &[]).await?).map(drop)
}

pub(crate) fn command(on: Endpoint<'_>, scope: Scope, program: impl AsRef<OsStr>) -> Command {
    match (on, scope) {
        (Endpoint::Here(_), Scope::System) if !rustix::process::geteuid().is_root() => {
            let mut sudo = Command::new("sudo");
            sudo.args((!io::stdin().is_terminal()).then_some("-n")).arg(program);
            sudo
        }
        (Endpoint::Machine(_), Scope::System) => {
            let mut arguments = Privilege::Root.arguments([program]);
            let mut raised = Command::new(arguments.next().expect("a privileged command has a program"));
            raised.args(arguments);
            raised
        }
        (Endpoint::Here(_) | Endpoint::Machine(_), Scope::User) | (Endpoint::Here(_), Scope::System) => Command::new(program),
    }
}

pub(crate) async fn ran(on: Endpoint<'_>, command: &mut Command, input: &[u8]) -> Result<(String, CommandOutput), SupervisorError> {
    let text = format!("{:?}", command.as_std());
    match on {
        Endpoint::Machine(machine) => {
            let std = command.as_std();
            Ok((text, machine.run(iter::chain([std.get_program()], std.get_args()), input, Privilege::Login).await?))
        }
        Endpoint::Here(_) => {
            let unrun = |source| SupervisorError::Unrun { command: text.clone(), source };
            let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn().map_err(unrun)?;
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

pub(crate) fn succeeded(on: Endpoint<'_>, read: (String, CommandOutput)) -> Result<CommandOutput, SupervisorError> { if read.1.status == 0 { Ok(read.1) } else { Err(failed(on, read)) } }

pub(crate) fn failed(on: Endpoint<'_>, (command, CommandOutput { stdout: _, stderr, status }): (String, CommandOutput)) -> SupervisorError {
    match on {
        Endpoint::Here(_) => SupervisorError::Exited { command, status: status.cast_signed(), said: String::from_utf8_lossy_owned(stderr) },
        Endpoint::Machine(machine) => match (CommandOutput { stdout: Vec::new(), stderr, status }).require_success(machine.host(), || command) {
            Ok(_) => unreachable!("failure requires a nonzero status"),
            Err(error) => error.into(),
        },
    }
}

pub(crate) fn staged<R>(file: &Path, mode: u32, mut source: R) -> io::Result<()>
where R: Read {
    let file = path::absolute(file)?;
    let folder = file.parent().unwrap_or(&file);
    let missing = folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1))?;
    fs_err::create_dir_all(folder)?;
    folder.ancestors().skip(1).take(missing).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())?;
    let mut staged = unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(&file)?;
    io::copy(&mut source, &mut staged)?;
    staged.set_permissions(Permissions::from_mode(mode))?;
    staged.commit()
}
