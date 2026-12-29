use core::ffi::c_int;
use core::future::poll_fn;
use core::mem::{MaybeUninit, zeroed};
use core::{ptr, task::Poll};
use std::io;

use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::raw_mode::{TerminalError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct StopHandler(());

impl StopHandler {
    pub(crate) fn install(handler: extern "C" fn(c_int)) -> io::Result<Option<Self>> {
        let kind = SignalKind::from_raw(libc::SIGTSTP);
        (disposition(kind, None)? == libc::SIG_DFL).then(|| Self::replace(kind, handler).map(|()| Self(()))).transpose()
    }

    pub(crate) fn replace(kind: SignalKind, handler: extern "C" fn(c_int)) -> io::Result<()> { disposition(kind, Some((handler as *const ()).expose_provenance())).map(drop) }
}

impl Drop for StopHandler {
    fn drop(&mut self) { drop(disposition(SignalKind::from_raw(libc::SIGTSTP), Some(libc::SIG_DFL))); }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn wait_for_signal(kinds: impl IntoIterator<Item = SignalKind>) -> Result<impl Future<Output = SignalKind> + Send + 'static, TerminalError> {
    let mut listeners = kinds.into_iter().map(|kind| listen(kind).map(|listener| (kind, listener))).collect::<Result<Vec<_>, _>>()?;
    Ok(poll_fn(move |cx| listeners.iter_mut().find_map(|(kind, listener)| listener.poll_recv(cx).is_ready().then_some(*kind)).map_or(Poll::Pending, Poll::Ready)))
}

pub(crate) fn listen(kind: SignalKind) -> Result<Signal, TerminalError> { signal(kind).map_err(during("listen for signals")) }

pub(crate) fn is_ignored(kind: SignalKind) -> io::Result<bool> { Ok(disposition(kind, None)? == libc::SIG_IGN) }

fn disposition(kind: SignalKind, handler: Option<libc::sighandler_t>) -> io::Result<libc::sighandler_t> {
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
