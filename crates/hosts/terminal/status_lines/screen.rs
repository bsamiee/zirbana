use core::ffi::c_int;
use core::sync::atomic::{AtomicI32, Ordering};
use core::{mem, time::Duration};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::sync::nonpoison::{Condvar, Mutex};
use std::sync::{LazyLock, Once};
use std::{panic::update_hook, thread};

use jiff::Timestamp;
use rustix::io::write;
use tokio::signal::unix::SignalKind;

use super::Status;
use super::delivery::{Stream, write_all};
use super::frame::Frame;
use crate::{capture::Capture, raw_mode::Terminal, signals::disposition};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) static SCREEN: LazyLock<Screen> = LazyLock::new(Screen::default);

static DRAWN: AtomicI32 = AtomicI32::new(-1);

const ERASE_BELOW: &[u8] = b"\r\x1b[J";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct State {
    lines: Option<Vec<Status<String, String>>>,
    output: Capture,
    pauses: usize,
    is_stale: bool,
}

impl State {
    const fn is_urgent(&self) -> bool { self.lines.is_none() || (self.pauses == 0 && !self.output.is_empty()) }

    fn is_idle(&self) -> bool { !self.is_urgent() && !self.is_stale && (self.pauses > 0 || self.lines.as_ref().is_some_and(Vec::is_empty)) }
}

#[derive(Debug)]
struct Canvas {
    terminal: Terminal,
    frame: Frame,
}

#[derive(Debug, Default)]
pub(super) struct Screen {
    canvas: Mutex<Option<Canvas>>,
    state: Mutex<State>,
    changed: Condvar,
}

impl Screen {
    // --- [CONTENTS]

    pub(super) fn print(&self, text: &[u8]) -> bool {
        let State { lines, output, .. } = &mut *self.state.lock();
        let queued = lines.as_ref().map(|_| output.push(text));
        self.changed.notify_one();
        queued.is_some()
    }

    pub(super) fn show(&self, lines: Vec<Status<String, String>>) {
        let mut state = self.state.lock();
        (state.lines, state.is_stale) = (Some(lines), true);
        self.changed.notify_one();
    }

    pub(super) fn pause(&self) -> io::Result<()> {
        let mut canvas = self.canvas.lock();
        let mut repaint = || canvas.as_mut().map_or(Ok(()), |canvas| self.paint(canvas));
        repaint()?;
        self.state.lock().pauses += 1;
        repaint().inspect_err(|_| self.resume())
    }

    pub(super) fn resume(&self) {
        self.state.lock().pauses -= 1;
        self.changed.notify_one();
    }

    fn close(&self) {
        self.state.lock().lines = None;
        self.changed.notify_one();
    }

    // --- [PAINTING]

    fn run(&self) {
        while self.wait() {
            drop(self.canvas.lock().as_mut().map(|canvas| self.paint(canvas)));
        }
        drop(self.canvas.lock().take().map(|mut canvas| self.paint(&mut canvas)));
    }

    fn wait(&self) -> bool {
        let mut state = self.state.lock();
        self.changed.wait_while(&mut state, |state| state.is_idle());
        _ = self.changed.wait_timeout_while(&mut state, Duration::from_secs(1), |state| !state.is_urgent() && !state.is_stale);
        _ = self.changed.wait_timeout_while(&mut state, Duration::from_millis(100), |state| !state.is_urgent() && state.is_stale);
        state.lines.is_some()
    }

    fn paint(&self, Canvas { terminal, frame }: &mut Canvas) -> io::Result<()> {
        let (window, is_foreground) = (terminal.size().ok(), terminal.foreground().is_some());
        let (above, next) = {
            let State { lines, output, pauses, is_stale } = &mut *self.state.lock();
            *is_stale = false;
            let (above, visible): (Vec<u8>, &[Status<String, String>]) = match (lines, pauses) {
                (Some(_), 1..) => (Vec::new(), &[]),
                (lines, _) => (mem::take(output).finish().into(), lines.as_deref().filter(|_| is_foreground).unwrap_or_default()),
            };
            (above, Frame::new(visible, window, Timestamp::now()))
        };
        let drawn = next.rows.first().map_or(-1, |_| terminal.as_fd().as_raw_fd());
        if above.is_empty() && next == *frame && DRAWN.load(Ordering::Acquire) == drawn {
            return Ok(());
        }
        let erasing: &[u8] = match DRAWN.swap(drawn, Ordering::AcqRel) {
            ..0 => b"",
            0.. => ERASE_BELOW,
        };
        let drawing = next.drawing();
        *frame = next;
        write_all(terminal.as_fd(), &[b"\x1b[?2026h".as_slice(), erasing, &above, drawing.as_bytes(), b"\x1b[?2026l"].concat())
    }
}

#[derive(Debug)]
struct StopHandler(());

impl StopHandler {
    fn install(handler: extern "C" fn(c_int)) -> io::Result<Option<Self>> {
        let kind = SignalKind::from_raw(libc::SIGTSTP);
        (disposition(kind, None)? == libc::SIG_DFL).then(|| Self::replace(kind, handler).map(|()| Self(()))).transpose()
    }

    fn replace(kind: SignalKind, handler: extern "C" fn(c_int)) -> io::Result<()> { disposition(kind, Some((handler as *const ()).expose_provenance())).map(drop) }
}

impl Drop for StopHandler {
    fn drop(&mut self) { drop(disposition(SignalKind::from_raw(libc::SIGTSTP), Some(libc::SIG_DFL))); }
}

#[derive(Debug)]
pub(super) struct Painter {
    thread: thread::JoinHandle<()>,
    pub(super) device: u64,
    _stopping: Option<StopHandler>,
}

impl Painter {
    pub(super) fn start(terminal: Terminal) -> io::Result<Self> {
        static HOOK: Once = Once::new();
        let Stream { device, .. } = Stream::duplicate(terminal.as_fd())?;
        let mut canvas = SCREEN.canvas.lock();
        canvas.is_none().ok_or_else(|| io::Error::new(ErrorKind::ResourceBusy, "the status lines of this process are open"))?;
        let stopping = StopHandler::install(stop)?;
        HOOK.call_once(|| {
            update_hook(|print, panic| {
                let _exclusive = SCREEN.canvas.try_lock();
                erase();
                print(panic);
            });
        });
        SCREEN.state.lock().lines = Some(Vec::new());
        let thread = thread::Builder::new().name("status-lines".to_owned()).spawn(|| SCREEN.run()).inspect_err(|_| SCREEN.close())?;
        *canvas = Some(Canvas { terminal, frame: Frame::default() });
        Ok(Self { thread, device, _stopping: stopping })
    }

    pub(super) fn finish(self) {
        SCREEN.close();
        drop(self.thread.join());
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn erase() {
    let drawn = Some(DRAWN.swap(-1, Ordering::AcqRel)).filter(|descriptor| *descriptor >= 0);
    #[expect(unsafe_code, reason = "The terminal stays open while its descriptor is in DRAWN")]
    let terminal = drawn.map(|descriptor| unsafe { BorrowedFd::borrow_raw(descriptor) });
    terminal.into_iter().for_each(|terminal| _ = write(terminal, ERASE_BELOW));
}

extern "C" fn stop(signal: c_int) {
    erase();
    #[expect(unsafe_code, reason = "The default action stops the process here, as the handler was reset when the signal arrived")]
    unsafe {
        libc::raise(signal)
    };
    drop(StopHandler::replace(SignalKind::from_raw(signal), stop));
}
