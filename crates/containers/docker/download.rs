use core::future::ready;
use core::iter;
use core::num::TryFromIntError;
use core::ops::ControlFlow;
use core::pin::pin;
use std::borrow::Cow;
use std::collections::{BTreeSet, TryReserveError};
use std::fs::Permissions;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::{io, panic, path};

use atomic_write_file::{AtomicWriteFile, unix};
use flate2::bufread::GzDecoder;
use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::{StreamExt, TryStreamExt};
use hmac_sha256::Hash;
use http::{Request, Response};
use http_body_util::BodyExt;
use hyper::body::{Body, Bytes};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use tar::{Archive, EntryType};
use tempfile::NamedTempFile;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::runtime::Handle;
use tokio::task;

use crate::{Call, DockerError};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug)]
pub enum Packed {
    File { program: PathBuf },
    Tarball { root: PathBuf, member: &'static str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn exchanged<S>(stream: S, call: &Call, request: Request<String>) -> Result<Response<Bytes>, DockerError>
where S: AsyncRead + AsyncWrite + Unpin {
    let broken = |source| DockerError::Exchange { call: call.clone(), source };
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await.map_err(broken)?;
    let exchange = async {
        let (head, body) = sender.send_request(request).await?.into_parts();
        let hint = body.size_hint().exact();
        let bytes = match body
            .into_data_stream()
            .try_filter(|chunk| ready(!chunk.is_empty()))
            .try_fold(Either::<_, Vec<u8>>::Left(Bytes::new()), async |held, chunk| {
                Ok(match held {
                    Either::Left(first) if first.is_empty() => Either::Left(chunk),
                    Either::Left(first) => {
                        let mut joined = reserved(hint);
                        joined.reserve(first.len().saturating_add(chunk.len()));
                        joined.extend_from_slice(&first);
                        joined.extend_from_slice(&chunk);
                        Either::Right(joined)
                    }
                    Either::Right(mut joined) => {
                        joined.extend_from_slice(&chunk);
                        Either::Right(joined)
                    }
                })
            })
            .await?
        {
            Either::Left(single) => single,
            Either::Right(joined) => Bytes::from(joined),
        };
        Ok::<_, hyper::Error>(Response::from_parts(head, bytes))
    };
    match select(pin!(exchange), pin!(connection)).await {
        Either::Left((answer, _)) => answer,
        Either::Right((Err(closed), _)) => Err(closed),
        Either::Right((Ok(()), pending)) => pending.await,
    }
    .map_err(broken)
}

pub fn client(redirects: Policy) -> Result<Client, DockerError> { Client::builder().https_only(true).redirect(redirects).no_proxy().build().map_err(DockerError::Client) }

pub async fn fetched(url: &'static str, sha256: [u8; 32]) -> Result<Vec<u8>, DockerError> {
    let answer = response(url).await?;
    let initial = reserved(answer.content_length());
    let (bytes, hash) = answer
        .bytes_stream()
        .map_err(|source| DockerError::Sent { call: Call::Fetch { url }, source })
        .try_fold((initial, Hash::new()), async |(mut collected, mut digest), chunk| {
            digest.update(&chunk);
            collected.extend_from_slice(&chunk);
            Ok((collected, digest))
        })
        .await?;
    let found = hash.finalize();
    (found == sha256).then_some(bytes).ok_or(DockerError::Mismatch { url, pinned: sha256, found })
}

pub async fn installed(url: &'static str, sha256: [u8; 32], packed: Packed) -> Result<(), DockerError> {
    const BUFFER: usize = 64 * 1024;
    fn unpacked<R>(source: R, root: &Path, member: &str) -> io::Result<bool>
    where R: Read {
        fn copied<S, W>(reader: &mut S, writer: &mut W, scratch: &mut [u8]) -> io::Result<()>
        where
            S: Read,
            W: Write,
        {
            iter::from_fn(|| match reader.read(scratch) {
                Ok(0) => None,
                Ok(count) => Some(scratch.get(..count).map_or(Ok(()), |slice| writer.write_all(slice))),
                Err(interrupted) if interrupted.kind() == io::ErrorKind::Interrupted => Some(Ok(())),
                Err(error) => Some(Err(error)),
            })
            .collect()
        }
        let base = path::absolute(root)?;
        let mut synced = BTreeSet::new();
        let mut scratch = vec![0_u8; BUFFER];
        let mut ensure = |folder: &Path| -> io::Result<()> {
            if !synced.contains(folder) {
                let missing = missing_dirs(folder)?;
                (missing > 0).then(|| fs_err::create_dir_all(folder)).transpose()?;
                synced.extend(folder.ancestors().take(missing + 1).map(Path::to_path_buf));
            }
            Ok(())
        };
        let held = Archive::new(GzDecoder::new(BufReader::with_capacity(BUFFER, source))).entries()?.try_fold(false, |found, item| {
            let mut entry = item?;
            let raw = entry.path()?;
            let matched = raw.as_ref() == member;
            let kind = entry.header().entry_type();
            let destination = match kind {
                EntryType::Directory => None,
                _ => raw
                    .components()
                    .try_fold(base.clone(), |mut built, part| match part {
                        Component::Prefix(_) | Component::RootDir | Component::CurDir => Some(built),
                        Component::ParentDir => None,
                        Component::Normal(segment) => {
                            built.push(segment);
                            Some(built)
                        }
                    })
                    .filter(|built| built != &base),
            };
            drop(raw);
            let placed = match (kind, destination) {
                (EntryType::Directory, _) | (EntryType::Regular, None) => Ok(()),
                (EntryType::Regular, Some(target)) => {
                    let mode = entry.header().mode()?;
                    let parent = target.parent().unwrap_or(&base);
                    ensure(parent)?;
                    let mut temp = NamedTempFile::new_in(parent)?;
                    copied(&mut entry, temp.as_file_mut(), &mut scratch)?;
                    temp.as_file().set_permissions(Permissions::from_mode(mode))?;
                    rustix::io::retry_on_intr(|| rustix::fs::fsync(&temp))?;
                    temp.persist(&target).map(drop).map_err(io::Error::from)
                }
                (_, other) => {
                    other.as_deref().and_then(Path::parent).map(&mut ensure).transpose()?;
                    entry.unpack_in(&base).map(drop)
                }
            };
            placed.map(|()| found || matched)
        })?;
        synced.iter().try_for_each(|folder| {
            let dir = fs_err::File::open(folder)?;
            rustix::io::retry_on_intr(|| rustix::fs::fsync(&dir)).map_err(io::Error::from)
        })?;
        Ok(held)
    }
    let executable = match &packed {
        Packed::File { program } => Cow::Borrowed(program.as_path()),
        Packed::Tarball { root, member } => Cow::Owned(root.join(member)),
    };
    let receipt = executable.with_added_extension("sha256");
    let current = match fs_err::tokio::read(&receipt).await {
        Ok(held) => Ok(held == sha256 && fs_err::tokio::try_exists(&executable).await?),
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(DockerError::from(source)),
    }?;
    if current {
        Ok(())
    } else {
        let answer = response(url).await?;
        let length = answer.content_length();
        let mut chunks = answer.bytes_stream();
        let (guard, mut stopped) = oneshot::channel::<()>();
        let handle = Handle::current();
        let placing = task::spawn_blocking(move || -> Result<(), DockerError> {
            let capacity = match length.map(usize::try_from) {
                Some(Ok(size)) => size.min(BUFFER),
                Some(Err(TryFromIntError { .. })) | None => BUFFER,
            };
            let mut stream = |file: &mut std::fs::File| -> Result<bool, DockerError> {
                let mut writer = BufWriter::with_capacity(capacity, file);
                let flow = iter::from_fn(|| match handle.block_on(select(&mut stopped, chunks.next())) {
                    Either::Left(_) => Some(ControlFlow::Break(Ok(()))),
                    Either::Right((Some(Ok(chunk)), _)) => Some(ControlFlow::Continue(chunk)),
                    Either::Right((Some(Err(source)), _)) => Some(ControlFlow::Break(Err(DockerError::Sent { call: Call::Fetch { url }, source }))),
                    Either::Right((None, _)) => None,
                })
                .try_fold(Hash::new(), |mut digest, step| match step {
                    ControlFlow::Continue(chunk) => {
                        digest.update(&chunk);
                        match writer.write_all(&chunk) {
                            Ok(()) => ControlFlow::Continue(digest),
                            Err(source) => ControlFlow::Break(Err(DockerError::from(source))),
                        }
                    }
                    ControlFlow::Break(outcome) => ControlFlow::Break(outcome),
                });
                match flow {
                    ControlFlow::Break(outcome) => outcome.map(|()| false),
                    ControlFlow::Continue(digest) => {
                        let found = digest.finalize();
                        (found == sha256).ok_or(DockerError::Mismatch { url, pinned: sha256, found })?;
                        writer.flush()?;
                        Ok(true)
                    }
                }
            };
            let verified = match packed {
                Packed::File { program } => {
                    let mut installer = staging(&program, 0o755)?;
                    let done = stream(installer.as_file_mut())?;
                    done.then(|| {
                        installer.set_permissions(Permissions::from_mode(0o755))?;
                        installer.commit()
                    })
                    .transpose()?;
                    done
                }
                Packed::Tarball { root, member } => {
                    let mut archive = tempfile::tempfile()?;
                    let done = stream(&mut archive)?;
                    done.then(|| -> Result<(), DockerError> {
                        archive.rewind()?;
                        unpacked(archive, &root, member)?.ok_or(DockerError::Unpacked { url, member })
                    })
                    .transpose()?;
                    done
                }
            };
            verified.then(|| staged(&receipt, 0o644, sha256.as_slice())).transpose()?;
            Ok(())
        });
        let outcome = placing.await;
        drop(guard);
        match outcome {
            Ok(placed) => placed,
            Err(joined) => match joined.try_into_panic() {
                Ok(payload) => panic::resume_unwind(payload),
                Err(aborted) => Err(io::Error::from(aborted).into()),
            },
        }
    }
}

pub fn staged<R>(file: &Path, mode: u32, mut source: R) -> io::Result<()>
where R: Read {
    let mut writer = staging(file, mode)?;
    io::copy(&mut source, writer.as_file_mut())?;
    writer.set_permissions(Permissions::from_mode(mode))?;
    writer.commit()
}

async fn response(url: &'static str) -> Result<reqwest::Response, DockerError> {
    static HTTP: OnceLock<Client> = OnceLock::new();
    let call = Call::Fetch { url };
    let sent = |source| DockerError::Sent { call: call.clone(), source };
    let answer = HTTP.get_or_try_init(|| client(Policy::default()))?.get(url).send().await.map_err(sent)?;
    match answer.status() {
        StatusCode::OK => Ok(answer),
        status => {
            let body = answer.bytes().await.map_err(sent)?;
            Err(DockerError::Answered { call, status, body: String::from_utf8_lossy_owned(body.into()) })
        }
    }
}

fn reserved(hint: Option<u64>) -> Vec<u8> {
    match hint.map(usize::try_from) {
        Some(Ok(size)) => {
            let mut bytes = Vec::new();
            match bytes.try_reserve_exact(size) {
                Ok(()) | Err(TryReserveError { .. }) => bytes,
            }
        }
        Some(Err(TryFromIntError { .. })) | None => Vec::new(),
    }
}

fn staging(file: &Path, mode: u32) -> io::Result<AtomicWriteFile> {
    let open = |target: &Path| unix::OpenOptionsExt::preserve_mode(&mut AtomicWriteFile::options(), false).mode(mode).open(target);
    match open(file) {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => {
            let absolute = path::absolute(file)?;
            let folder = absolute.parent().unwrap_or(&absolute);
            let missing = missing_dirs(folder)?;
            fs_err::create_dir_all(folder)?;
            folder.ancestors().skip(1).take(missing).try_for_each(|parent| fs_err::File::open(parent)?.sync_all())?;
            open(&absolute)
        }
        opened => opened,
    }
}

fn missing_dirs(folder: &Path) -> io::Result<usize> { folder.ancestors().map(fs_err::exists).take_while(|held| !matches!(held, Ok(true))).try_fold(0, |count, held| held.map(|_| count + 1)) }
