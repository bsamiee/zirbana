use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::fs::MetadataExt;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, OnceLock, nonpoison::Mutex};
use std::thread;

use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::{Errno, retry_on_intr, write};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Stream {
    file: File,
    pub(super) device: u64,
    failure: OnceLock<ErrorKind>,
}

impl Stream {
    pub(super) fn duplicate(stream: BorrowedFd<'_>) -> io::Result<Self> {
        let file = File::from(stream.try_clone_to_owned()?);
        let device = file.metadata()?.rdev();
        Ok(Self { file, device, failure: OnceLock::new() })
    }
}

#[derive(Debug, Clone)]
pub(super) struct Queue(Arc<Mutex<Option<Sender<(Arc<Stream>, Vec<u8>)>>>>);

impl Queue {
    pub(super) fn start() -> io::Result<(Self, thread::JoinHandle<()>)> {
        let (sender, texts) = channel::<(Arc<Stream>, Vec<u8>)>();
        let deliver = move || texts.into_iter().for_each(|(stream, text)| write_all(stream.file.as_fd(), &text).unwrap_or_else(|failure| _ = stream.failure.set(failure.kind())));
        let thread = thread::Builder::new().name("line-writers".to_owned()).spawn(deliver)?;
        Ok((Self(Arc::new(Mutex::new(Some(sender)))), thread))
    }

    pub(super) fn close(&self) { drop(self.0.lock().take()); }

    pub(super) fn write(&self, stream: &Arc<Stream>, text: Vec<u8>) -> io::Result<()> {
        let sender = self.0.lock().clone();
        match (stream.failure.get(), sender) {
            (Some(&failure), _) => Err(failure.into()),
            (None, Some(sender)) => sender.send((stream.clone(), text)).map_err(|_| ErrorKind::BrokenPipe.into()),
            (None, None) => write_all(stream.file.as_fd(), &text),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn write_all(stream: BorrowedFd<'_>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        match retry_on_intr(|| write(stream, bytes)) {
            Ok(written) => (_, bytes) = bytes.split_at(written),
            Err(Errno::AGAIN) => _ = retry_on_intr(|| poll(&mut [PollFd::new(&stream, PollFlags::OUT)], None))?,
            Err(source) => return Err(source.into()),
        }
    }
    Ok(())
}
