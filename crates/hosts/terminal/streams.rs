use core::pin::Pin;
use core::task::{Context, Poll};
use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::nonpoison::Mutex;

use rustix::fs::{Dev, FileType, OFlags, Stat, fcntl_getfl, fcntl_setfl, fstat};
use rustix::io::{Errno, fcntl_dupfd_cloexec, retry_on_intr};
use rustix::termios::isatty;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::unix::pipe::{Receiver, Sender};
use tokio_util::either::Either;

// --- [DESCRIPTORS] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FileIdentity(Dev, u64);

impl From<Stat> for FileIdentity {
    fn from(status: Stat) -> Self { Self(status.st_dev, status.st_ino) }
}

pub fn reader(fd: BorrowedFd<'_>) -> io::Result<impl AsyncRead + Unpin + use<>> { stream(fd, Receiver::from_owned_fd_unchecked) }

pub fn writer(fd: BorrowedFd<'_>) -> io::Result<impl AsyncWrite + Unpin + use<>> { stream(fd, Sender::from_owned_fd_unchecked) }

pub async fn write_output(output: &mut Option<impl AsyncWrite + Unpin>, bytes: &[u8]) -> io::Result<()> {
    let Some(writer) = output else { return Ok(()) };
    let outcome = async {
        writer.write_all(bytes).await?;
        writer.flush().await
    }
    .await;
    outcome.inspect_err(|_| *output = None)
}

struct Stream<I> {
    io: Either<I, File>,
    _flags: Option<FileFlags>,
}

impl<I: AsyncRead + Unpin> AsyncRead for Stream<I> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.io).poll_read(cx, buffer) }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for Stream<I> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut self.io).poll_write(cx, buffer) }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.io).poll_flush(cx) }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut self.io).poll_shutdown(cx) }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FileKey(FileIdentity, u32);

#[derive(Default)]
struct Active {
    users: usize,
    changed: Vec<OwnedFd>,
}

static ACTIVE: Mutex<BTreeMap<FileKey, Active>> = Mutex::new(BTreeMap::new());

struct FileFlags(FileKey);

impl FileFlags {
    fn nonblocking(fd: BorrowedFd<'_>, file: Stat) -> io::Result<Self> {
        let mut active = ACTIVE.lock();
        let old = retry_on_intr(|| fcntl_getfl(fd))?;
        let key = FileKey(file.into(), (old & OFlags::ACCMODE).bits());
        let changed = (!old.contains(OFlags::NONBLOCK))
            .then(|| {
                let restore = duplicate(fd)?;
                retry_on_intr(|| fcntl_setfl(fd, old | OFlags::NONBLOCK))?;
                Ok::<_, Errno>(restore)
            })
            .transpose()?;
        let entry = active.entry(key).or_default();
        entry.users += 1;
        entry.changed.extend(changed);
        Ok(Self(key))
    }
}

impl Drop for FileFlags {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock();
        match active.entry(self.0) {
            Entry::Occupied(held) if held.get().users == 1 => held.remove().changed.into_iter().for_each(|fd| {
                let flags = retry_on_intr(|| fcntl_getfl(&fd));
                let restored = flags.and_then(|flags| retry_on_intr(|| fcntl_setfl(&fd, flags - OFlags::NONBLOCK)));
                restored.unwrap_or_else(|error| tracing::warn!(%error, "could not restore standard I/O flags"));
            }),
            Entry::Occupied(mut held) => held.get_mut().users -= 1,
            Entry::Vacant(_) => (),
        }
    }
}

fn stream<I>(fd: BorrowedFd<'_>, poll: fn(OwnedFd) -> io::Result<I>) -> io::Result<Stream<I>> {
    let status = fstat(fd)?;
    let file = || Ok(Stream { io: Either::Right(File::from_std(duplicate(fd)?.into())), _flags: None });
    match FileType::from_raw_mode(status.st_mode) {
        FileType::RegularFile | FileType::BlockDevice | FileType::Directory => file(),
        kind => {
            let stream = duplicate(fd)?;
            let flags = FileFlags::nonblocking(stream.as_fd(), status)?;
            match poll(stream) {
                Ok(stream) => Ok(Stream { io: Either::Left(stream), _flags: Some(flags) }),
                Err(error) if kind == FileType::CharacterDevice && !isatty(fd) && matches!(Errno::from_io_error(&error), Some(Errno::PERM | Errno::INVAL | Errno::NODEV | Errno::OPNOTSUPP)) => {
                    drop(flags);
                    file()
                }
                Err(error) => Err(error),
            }
        }
    }
}

pub(crate) fn duplicate(fd: BorrowedFd<'_>) -> rustix::io::Result<OwnedFd> { retry_on_intr(|| fcntl_dupfd_cloexec(fd, 3)) }
