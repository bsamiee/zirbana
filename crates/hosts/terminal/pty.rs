use core::pin::pin;
use std::fs::File;
use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::fs::{Mode, OFlags, open};
use rustix::io::{Errno, retry_on_intr};
use rustix::param::page_size;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{OptionalActions, Winsize, tcgetattr, tcsetattr, tcsetwinsize};
use tokio::io::AsyncWrite;
use tokio::net::unix::pipe::Receiver;

use crate::console::deliver;
use crate::raw_mode::{TerminalError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Pty {
    controller: Receiver,
}

impl Pty {
    pub fn open() -> Result<(Self, OwnedFd), TerminalError> {
        let opening = || {
            let access = OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC;
            let controller = openpt(OpenptFlags::from_bits_retain((access | OFlags::NONBLOCK).bits()))?;
            grantpt(&controller)?;
            unlockpt(&controller)?;
            let peer = open(ptsname(&controller, Vec::new())?, access, Mode::empty())?;
            let mut settings = tcgetattr(&peer)?;
            settings.make_raw();
            retry_on_intr(|| tcsetattr(&peer, OptionalActions::Now, &settings))?;
            Ok::<_, io::Error>((Self { controller: Receiver::from_owned_fd_unchecked(controller)? }, peer))
        };
        opening().map_err(during("open a pseudoterminal"))
    }

    pub fn resize(&self, window: Winsize) -> Result<(), TerminalError> {
        retry_on_intr(|| tcsetwinsize(self, window)).map_err(during("resize the pseudoterminal"))
    }

    pub async fn relay(&self, destination: impl AsyncWrite + Unpin, exited: impl Future<Output = ()>) -> Result<(), TerminalError> {
        const QUEUED_AT_MOST: u64 = 1 << 16;
        let draining = "drain pseudoterminal output";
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
                received => received.map_err(during(draining))?,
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
