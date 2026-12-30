use core::future::poll_fn;
use core::mem::{MaybeUninit, zeroed};
use core::{ptr, task::Poll};
use std::io;

use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::errors::{TerminalError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Signals(Vec<(SignalKind, Signal)>);

impl Signals {
    pub fn listen(kinds: impl IntoIterator<Item = SignalKind>) -> Result<Self, TerminalError> {
        let listeners = kinds.into_iter().map(|kind| signal(kind).map(|listener| (kind, listener)));
        listeners.collect::<io::Result<_>>().map(Self).map_err(during("listen for signals"))
    }

    pub async fn recv(&mut self) -> SignalKind {
        poll_fn(|cx| self.0.iter_mut().find_map(|(kind, listener)| listener.poll_recv(cx).is_ready().then_some(*kind)).map_or(Poll::Pending, Poll::Ready)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn wait_for_signal(kinds: impl IntoIterator<Item = SignalKind>) -> Result<impl Future<Output = SignalKind> + Send + 'static, TerminalError> {
    let mut signals = Signals::listen(kinds)?;
    Ok(async move { signals.recv().await })
}

pub(crate) fn is_ignored(kind: SignalKind) -> io::Result<bool> { Ok(disposition(kind, None)? == libc::SIG_IGN) }

pub(crate) fn disposition(kind: SignalKind, handler: Option<libc::sighandler_t>) -> io::Result<libc::sighandler_t> {
    let mut previous = MaybeUninit::<libc::sigaction>::uninit();
    #[expect(unsafe_code, reason = "A zeroed action blocks no signal, handlers make calls that are safe in one, and sigaction initializes the previous action on success")]
    unsafe {
        let action = handler.map(|handler| libc::sigaction { sa_sigaction: handler, sa_flags: libc::SA_RESETHAND | libc::SA_NODEFER | libc::SA_RESTART, ..zeroed() });
        match libc::sigaction(kind.as_raw_value(), action.as_ref().map_or(ptr::null(), ptr::from_ref), previous.as_mut_ptr()) {
            0 => Ok(previous.assume_init().sa_sigaction),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
