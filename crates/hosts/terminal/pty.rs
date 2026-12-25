use core::pin::pin;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, retry_on_intr};
use rustix::param::page_size;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};
use tokio::io::AsyncWrite;
use tokio::net::unix::pipe::Receiver;

use crate::console::deliver;
use crate::errors::{Operation, TerminalError};
use crate::raw_mode::{attributes, set};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Pty {
    controller: Receiver,
}

impl Pty {
    pub fn open() -> Result<(Self, OwnedFd), TerminalError> {
        let opening = |source: io::Error| Operation::Control("open a pseudoterminal").failure(source);
        let (controller, peer) = pair().map_err(io::Error::from).map_err(opening)?;
        let mut settings = attributes(&peer)?;
        settings.make_raw();
        set(&peer, &settings)?;
        Ok((Self { controller: Receiver::from_owned_fd_unchecked(controller).map_err(opening)? }, peer))
    }

    pub fn resize(&self, window: Winsize) -> Result<(), TerminalError> {
        retry_on_intr(|| tcsetwinsize(self, window)).map_err(|source| Operation::Control("resize the pseudoterminal").failure(source))
    }

    pub async fn relay(&self, destination: impl AsyncWrite + Unpin, exited: impl Future<Output = ()>) -> Result<(), TerminalError> {
        const QUEUED_AT_MOST: u64 = 1 << 16;
        let draining = Operation::Control("drain pseudoterminal output");
        let (mut destination, mut exited) = (Some(destination), pin!(exited));
        let mut bytes = Vec::with_capacity(page_size());
        loop {
            bytes.clear();
            let received = tokio::select! {
                biased;
                () = &mut exited => self.as_fd().try_clone_to_owned().and_then(|queue| File::from(queue).take(QUEUED_AT_MOST).read_to_end(&mut bytes)).map(|_| false),
                received = self.receive(&mut bytes) => received,
            };
            let is_open = match received {
                Err(ended) if ended.kind() == ErrorKind::WouldBlock || Errno::from_io_error(&ended) == Some(Errno::IO) => false,
                received => received.map_err(|source| draining.failure(source))?,
            };
            deliver(&mut destination, draining, &bytes).await?;
            if !is_open {
                return Ok(());
            }
        }
    }

    async fn receive(&self, bytes: &mut Vec<u8>) -> io::Result<bool> {
        loop {
            self.controller.readable().await?;
            match self.controller.try_read_buf(bytes) {
                Err(source) if source.kind() == ErrorKind::WouldBlock => (),
                received => break received.map(|length| length > 0),
            }
        }
    }
}

impl AsFd for Pty {
    fn as_fd(&self) -> BorrowedFd<'_> { self.controller.as_fd() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn pair() -> rustix::io::Result<(OwnedFd, OwnedFd)> {
    let access = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
    let controller = openpt(OpenptFlags::from_bits_retain((access | OFlags::NONBLOCK).bits()))?;
    grantpt(&controller)?;
    unlockpt(&controller)?;
    let peer = open(ptsname(&controller, Vec::new())?, access, Mode::empty())?;
    Ok((controller, peer))
}
